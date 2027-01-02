//! The video decoder trait and the built-in Motion-JPEG decoder.

use filmcraft_frame::VideoFrame;
use filmcraft_isobmff::{CodecConfig, SampleEntry};

use crate::{CodecError, Result};

/// A decoded picture with its presentation timestamp (track timescale).
pub struct DecodedFrame {
    pub pts: i64,
    pub frame: VideoFrame,
    /// Decoded in draft mode ([`VideoDecoder::set_draft`]): approximate, for reduced-resolution
    /// playback only.
    pub draft: bool,
}

/// A stateful video decoder. Samples are fed in decode order; pictures come out in
/// presentation order (a decoder with reordering may return zero or several per call).
pub trait VideoDecoder: Send {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>>;
    /// Drain pictures held for reordering (end of stream / before a seek).
    fn flush(&mut self) -> Vec<DecodedFrame>;
    /// Forget all state (called after seeking to a sync sample).
    fn reset(&mut self);
    fn name(&self) -> &str;
    /// Every picture is coded independently (no reordering, no references), so frames can be
    /// decoded in any order and in parallel by separate decoder instances.
    fn intra_only(&self) -> bool {
        false
    }
    /// Whether decoding can start at `sample` (`None`: unknown, trust the container's sync flags).
    /// Containers may flag samples as sync that the codec cannot start from (an MP4 without
    /// `stss` marks every sample), so codecs that can tell say so.
    fn is_random_access(&self, _sample: &[u8]) -> Option<bool> {
        None
    }
    /// Whether `sample` can be left out without changing any other picture: a non-reference
    /// picture. Decoding forward to a frame while catching up skips such samples when their
    /// frames are late ([`filmcraft_media::cancel::catch_up`]). False when unknown.
    fn is_disposable(&self, _sample: &[u8]) -> bool {
        false
    }
    /// Draft decoding for reduced-resolution playback (off by default; see
    /// [`filmcraft_media::cancel::with_draft`]): samples fed from now on may be decoded with
    /// shortcuts that only change pictures nothing references, which come out flagged
    /// [`DecodedFrame::draft`]. Decoders without such a mode ignore it.
    fn set_draft(&mut self, _on: bool) {}
    /// The decoder has not made its session yet and takes its parameters from the first key
    /// frame (a lazily set-up hardware VP9 decoder). False once it is running, and for decoders
    /// set up from the sample entry up front.
    fn awaits_keyframe(&self) -> bool {
        false
    }
    /// Made with fewer worker threads than a decoder for playback gets, because it was made for
    /// background work ([`filmcraft_media::cancel::with_background`]). A request for a monitor
    /// replaces such a decoder.
    fn thread_limited(&self) -> bool {
        false
    }
    /// Its pictures may differ from our own decoder's by the rounding its format leaves to
    /// decoders: it was registered with [`crate::register_video_decoder_with_tolerance`]
    /// (#6446). Requests for exact pictures
    /// ([`filmcraft_media::cancel::with_exact`]) are never served by it. A decoder does not
    /// implement this itself: the registration answers for it.
    fn tolerance(&self) -> bool {
        false
    }
}

/// Worker threads of the H.264 decoders made for background work (thumbnails): a frame-threaded
/// 4K decoder holds `threads + 2` pictures in flight (~0.5 GB with 16 threads), and the frame
/// workers already decode different files in parallel.
const BACKGROUND_H264_THREADS: usize = 2;

/// The NAL units of a length-prefixed (avcC / hvcC) sample one at a time, empty ones too, up to the
/// first that is cut short. For looking something up: [`filmcraft_bitstream::length_prefixed_nals`],
/// which the decoders need, lists all of them first, and the list of a damaged sample's empty units
/// is many times the sample's size.
pub(crate) fn nals(sample: &[u8], length_size: usize) -> impl Iterator<Item = &[u8]> {
    let mut rest = sample;
    std::iter::from_fn(move || {
        if !(1..=4).contains(&length_size) {
            return None;
        }
        let (prefix, after) = rest.split_at_checked(length_size)?;
        let (nal, next) = after.split_at_checked(prefix.iter().fold(0usize, |a, &b| (a << 8) | usize::from(b)))?;
        rest = next;
        Some(nal)
    })
}

/// NAL unit headers of a length-prefixed (avcC / hvcC) sample: the first two bytes of each unit, up
/// to the first empty one.
fn nal_headers(sample: &[u8], length_size: usize) -> impl Iterator<Item = (u8, u8)> + '_ {
    nals(sample, length_size).map_while(|n| Some((*n.first()?, n.get(1).copied().unwrap_or(0))))
}

/// H.264 (7.4.1): every coded slice (NAL types 1-5) of the access unit has nal_ref_idc 0.
pub fn h264_disposable(sample: &[u8], length_size: usize) -> bool {
    let mut slices = 0;
    for (h, _) in nal_headers(sample, length_size) {
        if (1..=5).contains(&(h & 0x1f)) {
            if h & 0x60 != 0 {
                return false;
            }
            slices += 1;
        }
    }
    slices > 0
}

/// Whether an H.264 access unit (its NAL units) is a random-access point: an IDR, or a
/// non-IDR one with a recovery point SEI of recovery_frame_cnt 0 (open GOP), the same rule as
/// the transport stream splitter's `key`.
pub(crate) fn h264_random_access<'a>(mut nals: impl Iterator<Item = &'a [u8]>) -> bool {
    nals.any(|n| match n.first().map(|h| h & 0x1f) {
        Some(5) => true,
        Some(6) => sei_has_recovery_point(n),
        _ => false,
    })
}

/// Whether an H.264 SEI NAL (`nal` is the NAL header byte and the payload) holds a recovery point
/// message (payloadType 6, H.264 D.1.7) with recovery_frame_cnt 0. The whole NAL is read, so a
/// recovery point after a large user-data message still counts. The cursor moves by checked
/// steps: a size that runs past the end ends the walk, where craft-media's
/// `mpegts::sei_has_recovery_point` lets a crafted size wrap its cursor on wasm32 and loop. The
/// walk reads the RBSP bytes in place, without copying the NAL: deciding whether to trust a
/// seek candidate takes no memory however large the sample.
fn sei_has_recovery_point(nal: &[u8]) -> bool {
    let payload = nal.get(1..).unwrap_or_default();
    // payload sizes are in RBSP bytes: emulation prevention bytes do not count
    let total = Rbsp::new(payload).count();
    let mut b = Rbsp::new(payload);
    let mut at = 0usize;
    // payloadType / payloadSize: bytes of 0xFF followed by the last byte; `None` past the end
    let read = |b: &mut Rbsp, at: &mut usize| -> Option<usize> {
        let mut v = 0usize;
        loop {
            let x = b.next()?;
            *at += 1;
            v = v.checked_add(x as usize)?;
            if x != 0xFF {
                return Some(v);
            }
        }
    };
    // each message takes at least two bytes, so the walk ends at the end of the NAL
    while total.saturating_sub(at) >= 2 {
        let (Some(ty), Some(size)) = (read(&mut b, &mut at), read(&mut b, &mut at)) else { return false };
        // a payload that runs past the end of the NAL ends the walk
        if size > total - at {
            return false;
        }
        // recovery_frame_cnt is ue(v): a leading 1 bit is the value 0, i.e. decoding from here is
        // correct at once. A count above 0 (gradual intra refresh) is not a safe seek point. It is
        // read from the payload only, never from the bytes after an empty one.
        let mut payload = b.by_ref().take(size);
        if payload.next().is_some_and(|x| ty == 6 && x & 0x80 != 0) {
            return true;
        }
        payload.for_each(drop);
        at += size;
    }
    false
}

/// The RBSP bytes of a NAL payload, read in place: an emulation prevention byte (a 3 after two
/// zeros) is left out.
struct Rbsp<'a> {
    bytes: std::slice::Iter<'a, u8>,
    zeros: usize,
}

impl<'a> Rbsp<'a> {
    fn new(payload: &'a [u8]) -> Self {
        Self { bytes: payload.iter(), zeros: 0 }
    }
}

impl Iterator for Rbsp<'_> {
    type Item = u8;
    fn next(&mut self) -> Option<u8> {
        loop {
            let x = *self.bytes.next()?;
            if self.zeros >= 2 && x == 3 {
                self.zeros = 0;
                continue;
            }
            self.zeros = if x == 0 { self.zeros + 1 } else { 0 };
            return Some(x);
        }
    }
}

/// The NAL units of a length-prefixed sample (`length_size` 1 to 4 bytes), walked in place
/// instead of collected: the same units as `filmcraft_bitstream::length_prefixed_nals`, and
/// `None` where it fails (a truncated sample, an invalid prefix width). The sample is checked
/// whole before the first unit is handed out, so an answer never rests on a sample that turns out
/// to be truncated.
pub(crate) fn length_prefixed_units(sample: &[u8], length_size: usize) -> Option<impl Iterator<Item = &[u8]>> {
    if !(1..=4).contains(&length_size) {
        return None;
    }
    let next = move |rest: &mut &'_ [u8]| -> Option<Option<usize>> {
        if rest.is_empty() {
            return Some(None);
        }
        let (prefix, after) = rest.split_at_checked(length_size)?;
        let len = prefix.iter().fold(0usize, |v, &b| (v << 8) | b as usize);
        if len > after.len() {
            return None;
        }
        *rest = after;
        Some(Some(len))
    };
    let mut rest = sample;
    while let Some(len) = next(&mut rest)? {
        rest = rest.get(len..)?;
    }
    let mut rest = sample;
    Some(std::iter::from_fn(move || {
        let len = next(&mut rest).flatten()?;
        let (unit, after) = rest.split_at_checked(len)?;
        rest = after;
        Some(unit)
    }))
}

/// Whether an HEVC access unit (its NAL units) is a random-access point: an IRAP picture
/// (IDR / CRA / BLA, types 16..=21).
pub(crate) fn hevc_random_access<'a>(mut nals: impl Iterator<Item = &'a [u8]>) -> bool {
    nals.any(|n| n.first().is_some_and(|h| (16..=21).contains(&((h >> 1) & 0x3F))))
}

/// [`h264_disposable`] for an Annex B (start-code) sample.
pub fn h264_disposable_annexb(sample: &[u8]) -> bool {
    let mut slices = 0;
    for n in filmcraft_bitstream::annexb_nals(sample) {
        let Some(&h) = n.first() else { continue };
        if (1..=5).contains(&(h & 0x1f)) {
            if h & 0x60 != 0 {
                return false;
            }
            slices += 1;
        }
    }
    slices > 0
}

/// HEVC (7.4.2.2): every VCL NAL unit is a sub-layer non-reference picture (TRAIL_N, TSA_N,
/// STSA_N, RADL_N, RASL_N, RSV_VCL_N10/12/14) of the highest temporal sub-layer, so no picture
/// references it. `highest_tid` = numTemporalLayers - 1 from the hvcC (None: unknown).
pub fn hevc_disposable(sample: &[u8], length_size: usize, highest_tid: Option<u8>) -> bool {
    let Some(top) = highest_tid else { return false };
    let mut slices = 0;
    for (h0, h1) in nal_headers(sample, length_size) {
        let t = (h0 >> 1) & 0x3f;
        if t < 32 {
            let tid = (h1 & 7).saturating_sub(1);
            if t > 14 || t % 2 == 1 || tid != top {
                return false;
            }
            slices += 1;
        }
    }
    slices > 0
}

/// A plane as a tight `w`×`h` buffer. Decoders hand over owned planes that usually are tight
/// already: those are moved, not copied (a 2160p 4:2:0 picture is 12 MB per copy).
pub(crate) fn tight_plane<T: Copy>(src: Vec<T>, stride: usize, w: usize, h: usize) -> Vec<T> {
    if stride == w && src.len() >= w * h {
        let mut v = src;
        v.truncate(w * h);
        return v;
    }
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        out.extend_from_slice(&src[y * stride..y * stride + w]);
    }
    out
}

/// Colour of an H.264 / HEVC picture from its VUI code points (ITU-T H.273), as the decoders
/// report it: BT.709 by default with the matrix guessed from the size, the signalled primaries,
/// matrix and transfer when known, and full range when flagged. Shared by the software and
/// hardware decoders so the two are interchangeable.
pub fn vui_color(width: u32, height: u32, primaries: u8, matrix: u8, transfer: u8, full_range: bool) -> filmcraft_color::ColorInfo {
    let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(width, height), ..filmcraft_color::ColorInfo::REC709 };
    if let Some(p) = primaries_from_code(primaries) {
        color.primaries = p;
    }
    if let Some(m) = crate::stream_color::matrix_from_code(matrix) {
        color.matrix = m;
    }
    if let Some(t) = filmcraft_color::Transfer::from_code(transfer) {
        color.transfer = t;
    }
    if full_range {
        color.range = filmcraft_color::Range::Full;
    }
    color
}

/// Pixel aspect ratio from a VUI sample aspect ratio ((0, 0) = unspecified = square).
pub fn sar_par(sar: (u16, u16)) -> (u32, u32) {
    if sar.0 > 0 && sar.1 > 0 { (sar.0 as u32, sar.1 as u32) } else { (1, 1) }
}

/// NAL length-prefix size of an `avcC` record (byte 4: lengthSizeMinusOne).
pub fn avcc_length_size(avcc: &[u8]) -> usize {
    filmcraft_isobmff::avcc_length_size(avcc)
}

/// NAL length-prefix size and highest TemporalId of an `hvcC` record.
pub fn hvcc_length_size_and_tid(hvcc: &[u8]) -> (usize, Option<u8>) {
    filmcraft_isobmff::hvcc_length_size_and_tid(hvcc)
}

/// A factory returns `None` when it does not handle the entry.
pub type VideoDecoderFactory = fn(&SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>>;

/// A decoder made by a factory registered with a tolerance
/// ([`crate::register_video_decoder_with_tolerance`]): the same decoder, answering
/// [`VideoDecoder::tolerance`] with true.
pub(crate) struct WithTolerance(pub(crate) Box<dyn VideoDecoder>);

impl VideoDecoder for WithTolerance {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        self.0.decode(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.0.flush()
    }
    fn reset(&mut self) {
        self.0.reset();
    }
    fn name(&self) -> &str {
        self.0.name()
    }
    fn intra_only(&self) -> bool {
        self.0.intra_only()
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.0.is_random_access(sample)
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.0.is_disposable(sample)
    }
    fn set_draft(&mut self, on: bool) {
        self.0.set_draft(on);
    }
    fn thread_limited(&self) -> bool {
        self.0.thread_limited()
    }
    fn tolerance(&self) -> bool {
        true
    }
}

/// Motion-JPEG / Photo-JPEG (each sample is a complete JPEG).
pub struct MjpegDecoder;

/// Convert decoded 8-bit Motion JPEG samples to RGBA, reporting a component count FilmCraft cannot show.
fn mjpeg_rgba(samples: &[u8], components: u8) -> Result<Vec<u8>> {
    craft_jpeg::to_rgba8(samples, components)
        .map_err(|craft_jpeg::UnsupportedComponents(n)| CodecError::Decode(format!("unsupported JPEG component count {n}")))
}

#[cfg(test)]
mod mjpeg_rgba_tests {
    use super::*;

    #[test]
    fn mjpeg_samples_convert_or_name_the_component_count() {
        assert_eq!(mjpeg_rgba(&[7], 1).unwrap(), [7, 7, 7, 255]);
        assert!(matches!(mjpeg_rgba(&[1, 2], 2), Err(CodecError::Decode(m)) if m == "unsupported JPEG component count 2"));
    }
}

impl VideoDecoder for MjpegDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let sample = craft_jpeg::with_avi1_default_huffman(sample);
        // mjpa samples may contain two fields; decode the first image (field-merging lands with interlace support).
        let adobe = craft_jpeg::adobe_transform(&sample);
        // `image::load_from_memory` previously used image::Limits::default(), which caps decoder
        // allocations at 512 MiB and has no pixel-count limit. Keep that memory ceiling and avoid
        // adding a separate pixel limit when routing through craft-jpeg.
        let mut limits = craft_jpeg::Limits::default();
        limits.max_pixels = u64::MAX;
        limits.max_alloc = 512 << 20;
        let decoded = craft_jpeg::decode(&sample, &limits, adobe).map_err(|e| CodecError::Decode(e.to_string()))?;
        let craft_jpeg::Samples::U8(samples) = decoded.samples else {
            return Err(CodecError::Decode("12-bit Motion JPEG is not supported by FilmCraft frames".into()));
        };
        let rgba = mjpeg_rgba(&samples, decoded.components)?;
        Ok(vec![DecodedFrame { pts, frame: VideoFrame::rgba8(decoded.width, decoded.height, rgba), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "Motion JPEG"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn mjpeg_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::Jpeg { .. }).then(|| Ok(Box::new(MjpegDecoder) as Box<dyn VideoDecoder>))
}

/// Our pure-Rust H.264 decoder (4:2:0 and 4:2:2, 8 to 10 bits; frame-threaded).
pub struct H264Decoder {
    avcc: Vec<u8>,
    dec: craft_video::h264::decode::Decoder,
    length_size: usize,
    draft: bool,
    /// Worker threads (a background decoder gets fewer).
    threads: usize,
}

impl H264Decoder {
    /// The worker threads for a decoder made now.
    fn threads_now() -> usize {
        if filmcraft_media::cancel::background() { BACKGROUND_H264_THREADS.min(h264_threads()) } else { h264_threads() }
    }

    fn make_inner(avcc: &[u8], threads: usize) -> Result<craft_video::h264::decode::Decoder> {
        let mut dec = craft_video::h264::decode::Decoder::with_threads(threads);
        if !avcc.is_empty() {
            dec.configure_avcc(avcc).map_err(h264_error)?;
        }
        Ok(dec)
    }

    pub fn new(avcc: Vec<u8>) -> Result<Self> {
        recycle_h264_planes();
        let threads = Self::threads_now();
        let dec = Self::make_inner(&avcc, threads)?;
        let length_size = avcc_length_size(&avcc);
        Ok(Self { avcc, dec, length_size, draft: false, threads })
    }
    /// A decoder for Annex B byte-stream samples (start codes, in-band parameter sets: MXF, TS).
    pub fn annexb() -> Self {
        recycle_h264_planes();
        let threads = Self::threads_now();
        Self { avcc: Vec::new(), dec: craft_video::h264::decode::Decoder::with_threads(threads), length_size: 0, draft: false, threads }
    }
    /// A decoded picture as a frame: 8-bit pictures as [`PixelData::Yuv8`], deeper ones as
    /// [`PixelData::Yuv16`] at the larger of the luma and chroma depths (a plane coded shallower
    /// is scaled up to it), 4:2:0 or 4:2:2 as coded.
    ///
    /// [`PixelData::Yuv8`]: filmcraft_frame::PixelData::Yuv8
    /// [`PixelData::Yuv16`]: filmcraft_frame::PixelData::Yuv16
    fn convert(p: craft_video::h264::decode::DecodedPicture) -> Result<DecodedFrame> {
        use craft_video::h264::decode::{ChromaFormat, Plane};
        use std::sync::Arc;
        let chroma = match p.chroma {
            ChromaFormat::C420 => filmcraft_frame::Chroma::C420,
            ChromaFormat::C422 => filmcraft_frame::Chroma::C422,
            other => return Err(CodecError::Unsupported(format!("H.264: chroma format {other:?}"))),
        };
        let (w, h) = (p.width as usize, p.height as usize);
        let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
        let (ys, uvs) = (p.y_stride, p.uv_stride);
        let data = match (p.y, p.u, p.v) {
            (Plane::U8(y), Plane::U8(u), Plane::U8(v)) => filmcraft_frame::PixelData::Yuv8 {
                planes: [Arc::new(tight_plane(y, ys, w, h)), Arc::new(tight_plane(u, uvs, cw, ch)), Arc::new(tight_plane(v, uvs, cw, ch))],
                chroma,
                alpha: None,
            },
            (y, u, v) => {
                let bits = p.bit_depth.max(p.bit_depth_chroma);
                let wide = |pl: Plane, depth: u32| -> Result<Vec<u16>> {
                    let up = bits.saturating_sub(depth);
                    match pl {
                        Plane::U16(v) if up == 0 => Ok(v),
                        Plane::U16(v) => Ok(v.into_iter().map(|s| s << up).collect()),
                        Plane::U8(v) => Ok(v.into_iter().map(|s| u16::from(s) << up).collect()),
                        _ => Err(CodecError::Unsupported("H.264: picture sample type".into())),
                    }
                };
                let (luma, chroma_depth) = (p.bit_depth, p.bit_depth_chroma);
                filmcraft_frame::PixelData::Yuv16 {
                    planes: [
                        Arc::new(tight_plane(wide(y, luma)?, ys, w, h)),
                        Arc::new(tight_plane(wide(u, chroma_depth)?, uvs, cw, ch)),
                        Arc::new(tight_plane(wide(v, chroma_depth)?, uvs, cw, ch)),
                    ],
                    chroma,
                    bits,
                    alpha: None,
                }
            }
        };
        let color = vui_color(p.width, p.height, p.color.primaries, p.color.matrix, p.color.transfer, p.color.full_range);
        let par = sar_par(p.sar);
        let frame = VideoFrame { width: p.width, height: p.height, data, color, par, pts: filmcraft_time::Tick::ZERO };
        Ok(DecodedFrame { pts: p.pts, frame, draft: p.draft })
    }
}

/// An H.264 decoder error as a [`CodecError`]: a feature the decoder does not implement (4:4:4,
/// monochrome, more than 10 bits...) is [`CodecError::Unsupported`], so the media pool shows the
/// unreadable slate instead of a black picture (#626); anything else is a decode error.
fn h264_error(e: craft_video::h264::decode::Error) -> CodecError {
    match e {
        craft_video::h264::decode::Error::Unsupported(what) => CodecError::Unsupported(format!("H.264: {what}")),
        e => CodecError::Decode(e.to_string()),
    }
}

impl VideoDecoder for H264Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode_pictures(sample, pts).map_err(h264_error)?;
        pics.into_iter().map(Self::convert).collect()
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush_pictures().into_iter().filter_map(|p| Self::convert(p).ok()).collect()
    }
    fn reset(&mut self) {
        self.dec.reset();
        if !self.avcc.is_empty() {
            let _ = self.dec.configure_avcc(&self.avcc);
        }
    }
    fn name(&self) -> &str {
        "FilmCraft H.264"
    }
    fn thread_limited(&self) -> bool {
        self.threads < h264_threads()
    }
    fn set_draft(&mut self, on: bool) {
        self.draft = on;
        self.dec.set_draft(on);
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        if self.length_size == 0 {
            return h264_disposable_annexb(sample);
        }
        h264_disposable(sample, self.length_size)
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        // Annex B samples carry their parameter sets; length-prefixed (avcC) samples are
        // walked the same way instead of answering "unknown", or an MP4 without `stss`
        // (every sample flagged sync) never steps back to a real random-access picture.
        // A truncated sample cannot be told (`None`: trust the container's sync flags).
        if self.length_size == 0 {
            return Some(h264_random_access(filmcraft_bitstream::annexb_nals(sample).into_iter()));
        }
        Some(h264_random_access(length_prefixed_units(sample, self.length_size)?))
    }
}

/// The H.264 decoder's output planes come from the frames the caches evicted
/// (`filmcraft_frame::pool`) instead of the allocator.
fn recycle_h264_planes() {
    craft_video::h264::decode::set_plane_allocator(filmcraft_frame::pool::take_u8);
}

/// Worker threads each H.264 decoder uses (frame threading; 1 on wasm).
pub fn h264_threads() -> usize {
    craft_video::h264::decode::default_threads()
}

pub fn h264_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Avc(a) => Some(H264Decoder::new(a.to_bytes()).map(|d| Box::new(d) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our pure-Rust HEVC decoder (Main / Main 10 and 4:2:2, frame-threaded).
pub struct HevcDecoder {
    hvcc: Vec<u8>,
    dec: craft_video::hevc::decode::Decoder,
    length_size: usize,
    highest_tid: Option<u8>,
}

impl HevcDecoder {
    pub fn new(hvcc: Vec<u8>) -> Result<Self> {
        let dec = craft_video::hevc::decode::Decoder::from_hvcc(&hvcc).map_err(hevc_error)?;
        let (length_size, highest_tid) = hvcc_length_size_and_tid(&hvcc);
        Ok(Self { hvcc, dec, length_size, highest_tid })
    }
    /// A decoder for Annex B byte-stream samples (start codes, in-band parameter sets: TS).
    pub fn annexb() -> Self {
        Self { hvcc: Vec::new(), dec: craft_video::hevc::decode::Decoder::new(), length_size: 0, highest_tid: None }
    }
    fn convert(p: craft_video::hevc::decode::Picture) -> DecodedFrame {
        use craft_video::hevc::decode::{ChromaFormat, Plane};
        use std::sync::Arc;
        let (w, h) = (p.width as usize, p.height as usize);
        let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
        let (ys, uvs) = (p.y_stride, p.uv_stride);
        let chroma = match p.chroma {
            ChromaFormat::C420 => filmcraft_frame::Chroma::C420,
            ChromaFormat::C422 => filmcraft_frame::Chroma::C422,
        };
        let wide = |pl: Plane| -> Vec<u16> {
            match pl {
                Plane::U16(v) => v,
                Plane::U8(v) => v.into_iter().map(u16::from).collect(),
            }
        };
        let data = match (p.y, p.u, p.v) {
            (Plane::U8(y), Plane::U8(u), Plane::U8(v)) => filmcraft_frame::PixelData::Yuv8 {
                planes: [Arc::new(tight_plane(y, ys, w, h)), Arc::new(tight_plane(u, uvs, cw, ch)), Arc::new(tight_plane(v, uvs, cw, ch))],
                chroma,
                alpha: None,
            },
            (y, u, v) => filmcraft_frame::PixelData::Yuv16 {
                planes: [Arc::new(tight_plane(wide(y), ys, w, h)), Arc::new(tight_plane(wide(u), uvs, cw, ch)), Arc::new(tight_plane(wide(v), uvs, cw, ch))],
                chroma,
                bits: p.bit_depth,
                alpha: None,
            },
        };
        let color = vui_color(p.width, p.height, p.color.primaries, p.color.matrix, p.color.transfer, p.color.full_range);
        let par = sar_par(p.sar);
        let frame = VideoFrame { width: p.width, height: p.height, data, color, par, pts: filmcraft_time::Tick::ZERO };
        DecodedFrame { pts: p.pts, frame, draft: p.draft }
    }
}

/// An HEVC decoder error as a [`CodecError`] (see [`h264_error`]).
fn hevc_error(e: craft_video::hevc::decode::Error) -> CodecError {
    match e {
        craft_video::hevc::decode::Error::Unsupported(what) => CodecError::Unsupported(format!("HEVC: {what}")),
        e => CodecError::Decode(e.to_string()),
    }
}

impl VideoDecoder for HevcDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(hevc_error)?;
        Ok(pics.into_iter().map(Self::convert).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().map(Self::convert).collect()
    }
    fn reset(&mut self) {
        if self.hvcc.is_empty() {
            self.dec = craft_video::hevc::decode::Decoder::new();
        } else if let Ok(d) = craft_video::hevc::decode::Decoder::from_hvcc(&self.hvcc) {
            self.dec = d;
        }
    }
    fn name(&self) -> &str {
        "FilmCraft HEVC"
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        hevc_disposable(sample, self.length_size, self.highest_tid)
    }
    fn set_draft(&mut self, on: bool) {
        self.dec.set_draft(on);
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        // Annex B samples carry their parameter sets: an IDR / CRA / BLA access unit is a
        // starting point. Length-prefixed (hvcC) samples are walked the same way instead of
        // answering "unknown" (see the H.264 note above); a truncated sample cannot be told.
        if self.length_size == 0 {
            return Some(hevc_random_access(filmcraft_bitstream::annexb_nals(sample).into_iter()));
        }
        Some(hevc_random_access(length_prefixed_units(sample, self.length_size)?))
    }
}

pub fn hevc_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Hevc(c) => Some(HevcDecoder::new(c.to_bytes()).map(|d| Box::new(d) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our pure-Rust VP9 decoder (profiles 0-3, 8/10/12-bit; tile columns and loop filter decode in
/// parallel).
pub struct Vp9Decoder {
    dec: craft_video::vp9::decode::Decoder,
    /// Container colour (vpcC / Matroska `Colour`): transfer and primaries are not in the VP9
    /// bitstream.
    transfer: Option<filmcraft_color::Transfer>,
    primaries: Option<filmcraft_color::Primaries>,
}

/// Colour primaries from an ISO/IEC 23091-2 code.
pub(crate) fn primaries_from_code(c: u8) -> Option<filmcraft_color::Primaries> {
    // FilmCraft has historically let the next source supply primaries for code 7.
    if c == 7 { None } else { filmcraft_color::Primaries::from_code(c) }
}

impl Vp9Decoder {
    pub fn new(cfg: Option<&filmcraft_isobmff::VpcConfig>) -> Self {
        Self {
            dec: craft_video::vp9::decode::Decoder::new(),
            transfer: cfg.and_then(|c| filmcraft_color::Transfer::from_code(c.transfer_characteristics)),
            primaries: cfg.and_then(|c| primaries_from_code(c.colour_primaries)),
        }
    }

    /// `None` for a picture whose planes mix sample types (never produced by the decoder).
    fn convert(&self, p: craft_video::vp9::decode::Picture) -> Option<DecodedFrame> {
        use craft_video::vp9::decode::Plane;
        use filmcraft_color::Range;
        use filmcraft_frame::{Chroma, PixelData};
        use std::sync::Arc;
        let (w, h) = (p.width as usize, p.height as usize);
        let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
        // (shared with the hardware decoders: `hw_frame::vp9_color`)
        let color = crate::hw_frame::vp9_color(p.width, p.height, p.color.color_space, p.color.full_range, self.transfer, self.primaries);
        let (pts, draft) = (p.pts, p.draft);
        if p.color.color_space == 7 {
            // RGB (profiles 1 / 3, 4:4:4): the planes carry G, B, R.
            let shift = p.bit_depth - 8;
            let mut rgba = Vec::with_capacity(w * h * 4);
            for i in 0..w * h {
                rgba.extend_from_slice(&[(p.v.get(i) >> shift) as u8, (p.y.get(i) >> shift) as u8, (p.u.get(i) >> shift) as u8, 255]);
            }
            let mut frame = VideoFrame::rgba8(p.width, p.height, rgba);
            frame.color = filmcraft_color::ColorInfo { range: Range::Full, transfer: filmcraft_color::Transfer::Srgb, ..color };
            return Some(DecodedFrame { pts, frame, draft });
        }
        // 4:4:0 has no frame format of its own: chroma rows are repeated to 4:4:4.
        let (chroma, rows_440) = match (p.subsampling_x, p.subsampling_y) {
            (true, true) => (Chroma::C420, false),
            (true, false) => (Chroma::C422, false),
            (false, false) => (Chroma::C444, false),
            (false, true) => (Chroma::C444, true),
        };
        // planes are moved (tight already), not copied
        fn expand<T: Copy>(v: Vec<T>, cw: usize, ch: usize, h: usize, rows_440: bool) -> Vec<T> {
            if !rows_440 {
                return tight_plane(v, cw, cw, ch);
            }
            let mut out = Vec::with_capacity(cw * h);
            for y in 0..h {
                out.extend_from_slice(&v[(y >> 1) * cw..(y >> 1) * cw + cw]);
            }
            out
        }
        let data = match (p.y, p.u, p.v) {
            (Plane::U8(y), Plane::U8(u), Plane::U8(v)) => PixelData::Yuv8 {
                planes: [Arc::new(tight_plane(y, w, w, h)), Arc::new(expand(u, cw, ch, h, rows_440)), Arc::new(expand(v, cw, ch, h, rows_440))],
                chroma,
                alpha: None,
            },
            (Plane::U16(y), Plane::U16(u), Plane::U16(v)) => PixelData::Yuv16 {
                planes: [Arc::new(tight_plane(y, w, w, h)), Arc::new(expand(u, cw, ch, h, rows_440)), Arc::new(expand(v, cw, ch, h, rows_440))],
                chroma,
                bits: p.bit_depth,
                alpha: None,
            },
            _ => return None,
        };
        // render_size (the intended display size) is not applied: the container's display
        // dimensions / pixel aspect describe the presentation.
        let par = (1, 1);
        Some(DecodedFrame { pts, frame: VideoFrame { width: p.width, height: p.height, data, color, par, pts: filmcraft_time::Tick::ZERO }, draft })
    }
}

impl VideoDecoder for Vp9Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pics.into_iter().filter_map(|p| self.convert(p)).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().filter_map(|p| self.convert(p)).collect()
    }
    fn reset(&mut self) {
        self.dec.reset();
    }
    fn name(&self) -> &str {
        "FilmCraft VP9"
    }
    fn set_draft(&mut self, on: bool) {
        self.dec.set_draft(on);
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(craft_video::vp9::decode::is_keyframe(sample))
    }
}

pub fn vp9_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Vp9(c) => Some(Ok(Box::new(Vp9Decoder::new(Some(c))) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// VP8 container adapter (RFC 6386): WebM / Matroska `V_VP8` and MP4 `vp08`.
/// The bitstream decoder is provided by craft-video; this adapter maps its pictures into FilmCraft frames.
pub struct Vp8Decoder {
    dec: craft_video::vp8::Decoder,
}

impl Default for Vp8Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Vp8Decoder {
    pub fn new() -> Self {
        // Preserve the 2^26 padded-luma-sample limit of the app-owned decoder.
        Self { dec: craft_video::vp8::Decoder::with_max_luma_samples(1 << 26) }
    }

    fn convert(p: craft_video::vp8::Picture) -> DecodedFrame {
        use filmcraft_frame::{Chroma, PixelData};
        use std::sync::Arc;
        // color_space 0 is BT.601 YUV (RFC 6386 9.2), studio swing; a container's Colour wins
        let color = crate::hw_frame::VP8_COLOR;
        let data = PixelData::Yuv8 { planes: [Arc::new(p.y), Arc::new(p.u), Arc::new(p.v)], chroma: Chroma::C420, alpha: None };
        let frame = VideoFrame { width: p.width, height: p.height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO };
        DecodedFrame { pts: p.pts, frame, draft: false }
    }
}

impl VideoDecoder for Vp8Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pic = self.dec.decode(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pic.map(Self::convert).into_iter().collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        // no reordering: every picture comes out with its frame
        Vec::new()
    }
    fn reset(&mut self) {
        self.dec.reset();
    }
    fn name(&self) -> &str {
        "FilmCraft VP8"
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(craft_video::vp8::is_keyframe(sample))
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.dec.is_disposable(sample)
    }
}

pub fn vp8_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    (e.format.0 == *b"vp08").then(|| Ok(Box::new(Vp8Decoder::new()) as Box<dyn VideoDecoder>))
}

/// Our AV1 decoder. The `av1C` configuration OBUs (sequence header) are fed before the first
/// sample and again after every reset.
pub struct Av1Decoder {
    dec: craft_video::av1::decode::Decoder,
    config_obus: Vec<u8>,
    primed: bool,
}

impl Av1Decoder {
    pub fn new(config_obus: Vec<u8>) -> Av1Decoder {
        Av1Decoder { dec: craft_video::av1::decode::Decoder::new(), config_obus, primed: false }
    }

    fn convert(p: craft_video::av1::decode::Picture, pts: i64) -> DecodedFrame {
        use std::sync::Arc;
        let draft = p.draft;
        let w = p.width as usize;
        let h = p.height as usize;
        // (shared with the hardware decoders: `hw_frame::av1_color`)
        let color = crate::hw_frame::av1_color(p.width, p.height, p.matrix_coefficients, p.transfer_characteristics, p.color_primaries, p.full_range);
        let chroma = match (p.subsampling_x, p.subsampling_y) {
            (1, 1) => filmcraft_frame::Chroma::C420,
            (1, 0) => filmcraft_frame::Chroma::C422,
            _ => filmcraft_frame::Chroma::C444,
        };
        let cw = (w + p.subsampling_x as usize) >> p.subsampling_x;
        let ch = (h + p.subsampling_y as usize) >> p.subsampling_y;
        let [y, mut u, mut v] = p.planes;
        if p.mono_chrome {
            u = vec![1u16 << (p.bit_depth - 1); cw * ch];
            v = u.clone();
        }
        let data = if p.bit_depth == 8 {
            let to8 = |p: Vec<u16>| Arc::new(p.into_iter().map(|v| v as u8).collect::<Vec<u8>>());
            filmcraft_frame::PixelData::Yuv8 { planes: [to8(y), to8(u), to8(v)], chroma, alpha: None }
        } else {
            filmcraft_frame::PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma, bits: p.bit_depth as u32, alpha: None }
        };
        DecodedFrame { pts, frame: VideoFrame { width: p.width, height: p.height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO }, draft }
    }
}

impl VideoDecoder for Av1Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if !self.primed {
            self.primed = true;
            if !self.config_obus.is_empty() {
                self.dec.decode(&self.config_obus).map_err(|e| CodecError::Decode(e.to_string()))?;
            }
        }
        // With frame threads pictures can come out of a later call; each carries its own pts.
        let pics = self.dec.decode_pts(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pics
            .into_iter()
            .map(|p| {
                let pts = p.pts;
                Self::convert(p, pts)
            })
            .collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec
            .flush()
            .into_iter()
            .map(|p| {
                let pts = p.pts;
                Self::convert(p, pts)
            })
            .collect()
    }
    fn reset(&mut self) {
        self.dec = craft_video::av1::decode::Decoder::new();
        self.primed = false;
    }
    fn name(&self) -> &str {
        "FilmCraft AV1"
    }
    fn set_draft(&mut self, on: bool) {
        self.dec.set_draft(on);
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(craft_video::av1::decode::is_key_frame_unit(sample))
    }
}

pub fn av1_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Av1(c) => Some(Ok(Box::new(Av1Decoder::new(c.config_obus.clone())) as Box<dyn VideoDecoder>)),
        _ => None,
    }
}

/// Our ProRes decoder (every frame is intra; slices decode in parallel).
pub struct ProResDecoder;

impl VideoDecoder for ProResDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        use std::sync::Arc;
        let f = decode_prores_frame(sample).map_err(|e| CodecError::Decode(e.to_string()))?;
        let chroma = match f.chroma {
            craft_video::prores::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
            craft_video::prores::ChromaFormat::Yuv444 => filmcraft_frame::Chroma::C444,
        };
        // A header that leaves the matrix unspecified gets the one the stream info assumes for
        // the frame's size (BT.601 for SD), as H.264, HEVC, MPEG-2 and APV frames do.
        let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(f.width, f.height), ..filmcraft_color::ColorInfo::REC709 };
        if let Some(m) = crate::stream_color::matrix_from_code(f.color.matrix) {
            color.matrix = m;
        }
        if let Some(t) = filmcraft_color::Transfer::from_code(f.color.transfer) {
            color.transfer = t;
        }
        if let Some(p) = primaries_from_code(f.color.primaries) {
            color.primaries = p;
        }
        let frame = VideoFrame {
            width: f.width,
            height: f.height,
            data: filmcraft_frame::PixelData::Yuv16 {
                planes: [Arc::new(f.y), Arc::new(f.cb), Arc::new(f.cr)],
                chroma,
                bits: f.bit_depth as u32,
                alpha: f.alpha.map(Arc::new),
            },
            color,
            par: (1, 1),
            pts: filmcraft_time::Tick::ZERO,
        };
        Ok(vec![DecodedFrame { pts, frame, draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "FilmCraft ProRes"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn prores_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::ProRes { .. }).then(|| Ok(Box::new(ProResDecoder) as Box<dyn VideoDecoder>))
}

/// Our APV (Advanced Professional Video, RFC 9924) decoder (every frame is intra; tiles decode in
/// parallel).
pub struct ApvDecoder;

/// Convert a decoded APV frame to a [`VideoFrame`].
pub fn apv_to_video_frame(f: craft_video::apv::Frame) -> VideoFrame {
    use std::sync::Arc;
    let chroma = match f.chroma {
        craft_video::apv::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
        craft_video::apv::ChromaFormat::Monochrome | craft_video::apv::ChromaFormat::Yuv444 | craft_video::apv::ChromaFormat::Yuv4444 => {
            filmcraft_frame::Chroma::C444
        }
    };
    let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(f.width, f.height), ..filmcraft_color::ColorInfo::REC709 };
    if let Some(m) = crate::stream_color::matrix_from_code(f.color.matrix) {
        color.matrix = m;
    }
    if let Some(t) = filmcraft_color::Transfer::from_code(f.color.transfer) {
        color.transfer = t;
    }
    if let Some(p) = primaries_from_code(f.color.primaries) {
        color.primaries = p;
    }
    if f.color.full_range {
        color.range = filmcraft_color::Range::Full;
    }
    let neutral = 1u16 << f.bit_depth.saturating_sub(1);
    let (cb, cr) = if f.chroma == craft_video::apv::ChromaFormat::Monochrome {
        let u = vec![neutral; (f.width as usize) * (f.height as usize)];
        (u.clone(), u)
    } else {
        (f.cb, f.cr)
    };
    let data = if f.bit_depth == 8 {
        let to8 = |p: Vec<u16>| Arc::new(p.into_iter().map(|v| v as u8).collect::<Vec<u8>>());
        filmcraft_frame::PixelData::Yuv8 { planes: [to8(f.y), to8(cb), to8(cr)], chroma, alpha: f.alpha.map(to8) }
    } else {
        filmcraft_frame::PixelData::Yuv16 {
            planes: [Arc::new(f.y), Arc::new(cb), Arc::new(cr)],
            chroma,
            bits: f.bit_depth as u32,
            alpha: f.alpha.map(Arc::new),
        }
    };
    VideoFrame { width: f.width, height: f.height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO }
}

impl VideoDecoder for ApvDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let f = craft_video::apv::decode_frame(sample).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(vec![DecodedFrame { pts, frame: apv_to_video_frame(f), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "FilmCraft APV"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn apv_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::Apv(_)).then(|| Ok(Box::new(ApvDecoder) as Box<dyn VideoDecoder>))
}

/// Our DNxHD / DNxHR (VC-3) decoder (every frame is intra; macroblock rows decode in parallel).
pub struct DnxDecoder;

/// Convert a decoded VC-3 frame to a [`VideoFrame`]. RGB (4:4:4) frames are converted to
/// BT.709 video-range Y'CbCr 4:4:4 at the coded depth.
pub fn dnx_to_video_frame(f: craft_video::dnx::Frame) -> VideoFrame {
    use std::sync::Arc;
    let chroma = match f.chroma {
        craft_video::dnx::ChromaFormat::Yuv420 => filmcraft_frame::Chroma::C420,
        craft_video::dnx::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
        craft_video::dnx::ChromaFormat::Yuv444 => filmcraft_frame::Chroma::C444,
    };
    let mut color = filmcraft_color::ColorInfo::REC709;
    if matches!(f.color_volume, craft_video::dnx::ColorVolume::Bt2020Ncl | craft_video::dnx::ColorVolume::Bt2020Cl) {
        color.matrix = filmcraft_color::Matrix::Bt2020Ncl;
        color.primaries = filmcraft_color::Primaries::Bt2020;
    }
    let (mut y, mut cb, mut cr) = (f.y, f.cb, f.cr);
    if f.rgb {
        // planes hold G, B, R (video range); derive Y'CbCr with the stream's matrix
        let (kr, kb) = color.matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let s = (1u32 << (f.bit_depth - 8)) as f32;
        let max = ((1u32 << f.bit_depth) - 1) as f32;
        let c = 224.0 / 219.0;
        for i in 0..y.len() {
            let (g, b, r) = (y[i] as f32, cb[i] as f32, cr[i] as f32);
            let yy = kr * r + kg * g + kb * b;
            let u = (b - yy) / (2.0 * (1.0 - kb)) * c + 128.0 * s;
            let v = (r - yy) / (2.0 * (1.0 - kr)) * c + 128.0 * s;
            y[i] = (yy + 0.5).clamp(0.0, max) as u16;
            cb[i] = (u + 0.5).clamp(0.0, max) as u16;
            cr[i] = (v + 0.5).clamp(0.0, max) as u16;
        }
    }
    let par = match f.par {
        (n, d) if n > 0 && d > 0 => (n as u32, d as u32),
        // thin rasters (1440 / 960 wide) are anamorphic 16:9
        _ if matches!(f.cid, 1244 | 1259 | 1260) => (4, 3),
        _ if f.cid == 1258 => (4, 3),
        _ => (1, 1),
    };
    let data = if f.bit_depth == 8 {
        let to8 = |p: Vec<u16>| Arc::new(p.into_iter().map(|v| v as u8).collect::<Vec<u8>>());
        filmcraft_frame::PixelData::Yuv8 { planes: [to8(y), to8(cb), to8(cr)], chroma, alpha: f.alpha.map(to8) }
    } else {
        filmcraft_frame::PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(cb), Arc::new(cr)], chroma, bits: f.bit_depth as u32, alpha: f.alpha.map(Arc::new) }
    };
    VideoFrame { width: f.width, height: f.height, data, color, par, pts: filmcraft_time::Tick::ZERO }
}

impl VideoDecoder for DnxDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let f = decode_dnx_frame(sample).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(vec![DecodedFrame { pts, frame: dnx_to_video_frame(f), draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "FilmCraft DNxHD/DNxHR"
    }
    fn intra_only(&self) -> bool {
        true
    }
}

pub fn dnx_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    matches!(e.codec, CodecConfig::Dnx { .. }).then(|| Ok(Box::new(DnxDecoder) as Box<dyn VideoDecoder>))
}

/// Our MPEG-1 / MPEG-2 video decoder (Main / 4:2:2 profile, field and frame pictures).
pub struct Mpeg2Decoder {
    dec: craft_video::mpeg2::Decoder,
    /// Sequence header (and extensions) fed after a reset, so a random-access point without its
    /// own sequence header decodes (MKV `CodecPrivate`, or the stream's first header).
    header: Vec<u8>,
}

impl Mpeg2Decoder {
    pub fn new(header: Vec<u8>) -> Self {
        let mut d = Self { dec: craft_video::mpeg2::Decoder::new(), header };
        d.prime();
        d
    }
    fn prime(&mut self) {
        if !self.header.is_empty()
            && let Err(e) = self.dec.decode(&self.header, 0)
        {
            log::debug!("MPEG-2 sequence header priming failed: {e:?}");
        }
    }
}

/// The sequence header with its extensions at the start of an MPEG video sample (up to the first
/// GOP or picture start code).
pub fn mpeg2_sequence_header(sample: &[u8]) -> Option<Vec<u8>> {
    let codes = craft_video::mpeg2::start_codes(sample);
    let (start, _) = *codes.iter().find(|c| c.1 == 0xB3)?;
    let end = codes.iter().find(|c| c.0 > start && matches!(c.1, 0x00 | 0xB8 | 0x01..=0xAF)).map_or(sample.len(), |c| c.0);
    Some(sample[start..end].to_vec())
}

/// Convert a decoded MPEG-1/2 picture. Colour comes from the sequence display extension
/// (defaults: BT.601 for SD, BT.709 for HD); the pixel aspect from the aspect ratio code.
pub fn mpeg2_to_video_frame(p: craft_video::mpeg2::Picture) -> VideoFrame {
    use std::sync::Arc;
    let info = &p.info;
    let mut color = filmcraft_color::ColorInfo { matrix: filmcraft_frame::default_matrix(p.width, p.height), ..filmcraft_color::ColorInfo::REC709 };
    if info.width <= 1024 && info.height <= 576 {
        color.primaries = if info.height == 576 || info.height == 608 { filmcraft_color::Primaries::Bt601_625 } else { filmcraft_color::Primaries::Bt601_525 };
    }
    if let Some((prim, transfer, matrix)) = info.colour {
        if let Some(m) = crate::stream_color::matrix_from_code(matrix) {
            color.matrix = m;
        }
        if let Some(t) = filmcraft_color::Transfer::from_code(transfer) {
            color.transfer = t;
        }
        if let Some(pr) = primaries_from_code(prim) {
            color.primaries = pr;
        }
    }
    let chroma = match p.chroma {
        craft_video::mpeg2::ChromaFormat::Yuv420 => filmcraft_frame::Chroma::C420,
        craft_video::mpeg2::ChromaFormat::Yuv422 => filmcraft_frame::Chroma::C422,
        craft_video::mpeg2::ChromaFormat::Yuv444 => filmcraft_frame::Chroma::C444,
    };
    let par = info.sar;
    VideoFrame {
        width: p.width,
        height: p.height,
        data: filmcraft_frame::PixelData::Yuv8 { planes: [Arc::new(p.y), Arc::new(p.cb), Arc::new(p.cr)], chroma, alpha: None },
        color,
        par: if par.0 > 0 && par.1 > 0 { par } else { (1, 1) },
        pts: filmcraft_time::Tick::ZERO,
    }
}

/// "YUV 4:2:2 8-bit, interlaced (upper field first)" for the media info.
pub fn mpeg2_pixel_format(info: &craft_video::mpeg2::SequenceInfo, field_order: Option<craft_video::mpeg2::FieldOrder>) -> String {
    let sub = match info.chroma {
        craft_video::mpeg2::ChromaFormat::Yuv420 => "4:2:0",
        craft_video::mpeg2::ChromaFormat::Yuv422 => "4:2:2",
        craft_video::mpeg2::ChromaFormat::Yuv444 => "4:4:4",
    };
    let scan = match field_order {
        Some(craft_video::mpeg2::FieldOrder::TopFirst) => ", interlaced (upper field first)",
        Some(craft_video::mpeg2::FieldOrder::BottomFirst) => ", interlaced (lower field first)",
        None => ", progressive",
    };
    format!("YUV {sub} 8-bit{scan}")
}

impl VideoDecoder for Mpeg2Decoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let pics = self.dec.decode(sample, pts).map_err(|e| CodecError::Decode(e.to_string()))?;
        Ok(pics.into_iter().map(|p| DecodedFrame { pts: p.pts, frame: mpeg2_to_video_frame(p), draft: false }).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.dec.flush().into_iter().map(|p| DecodedFrame { pts: p.pts, frame: mpeg2_to_video_frame(p), draft: false }).collect()
    }
    fn reset(&mut self) {
        self.dec.reset();
        self.prime();
    }
    fn name(&self) -> &str {
        "FilmCraft MPEG-2"
    }
    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        Some(craft_video::mpeg2::scan_access_unit(sample).is_intra())
    }
    fn is_disposable(&self, sample: &[u8]) -> bool {
        craft_video::mpeg2::scan_access_unit(sample).is_disposable()
    }
}

/// QuickTime / MP4 sample entries carrying MPEG-1/2 video: XDCAM (EX/HD/HD422), IMX, HDV,
/// generic `mp2v`/`mpg2`, and `mp4v` whose `esds` object type is MPEG-1/2 video (0x60-0x65, 0x6A).
fn is_mpeg2_entry(fourcc: &[u8; 4], raw: &[u8]) -> bool {
    match fourcc {
        b"mp2v" | b"mpg2" | b"m2v1" | b"mpg1" | b"m1v " | b"m1v1" | b"mx3n" | b"mx4n" | b"mx5n" | b"mx3p" | b"mx4p" | b"mx5p" | b"xdhd" | b"xdh2" => true,
        [b'x', b'd', b'v' | b'5', _] | [b'h', b'd', b'v', _] => true,
        b"mp4v" => filmcraft_isobmff::esds_object_type(raw).is_some_and(|t| (0x60..=0x65).contains(&t) || t == 0x6A),
        _ => false,
    }
}

pub(crate) fn raw_mov_layout(e: &SampleEntry) -> Option<RawLayout> {
    RawLayout::from_mov(e.format.0, e.video.as_ref()?.depth)
}

/// Uncompressed QuickTime / MP4 video (`raw ` RGB24 or ARGB32, `2vuy`, `v210`, #2340).
pub fn raw_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    let v = e.video.as_ref()?;
    let layout = raw_mov_layout(e)?;
    Some(RawVideoDecoder::with_layout(layout, u32::from(v.width), u32::from(v.height), false).map(|d| Box::new(d) as Box<dyn VideoDecoder>))
}

pub fn mpeg2_factory(e: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    match &e.codec {
        CodecConfig::Unknown { fourcc, raw } if is_mpeg2_entry(&fourcc.0, raw) => {
            // MKV puts the sequence header in CodecPrivate (passed as `raw` for `mp2v`)
            let header = if fourcc.0 == *b"mp2v" { mpeg2_sequence_header(raw).unwrap_or_default() } else { Vec::new() };
            Some(Ok(Box::new(Mpeg2Decoder::new(header)) as Box<dyn VideoDecoder>))
        }
        _ => None,
    }
}

#[cfg(test)]
mod sei_tests {
    use super::{h264_random_access, length_prefixed_units, sei_has_recovery_point};

    /// The wasm32 hang input: payloadType 0, then 16 843 009 `0xFF` size bytes and a `0x00`, a
    /// payloadSize of exactly `u32::MAX`, then the stop bit. On a 32-bit `usize` the old cursor
    /// saturated there and the next step wrapped.
    fn sei_size_u32_max() -> Vec<u8> {
        let mut n = vec![0x06, 0x00];
        n.extend(std::iter::repeat_n(0xFF, 16_843_009));
        n.extend([0x00, 0x80]);
        n
    }

    /// Access unit NALs with 4-byte length prefixes, as in an MP4 sample.
    fn avcc_sample(nals: &[&[u8]]) -> Vec<u8> {
        let mut s = Vec::new();
        for n in nals {
            s.extend((n.len() as u32).to_be_bytes());
            s.extend_from_slice(n);
        }
        s
    }

    fn random_access(sample: &[u8]) -> bool {
        let nals = filmcraft_bitstream::length_prefixed_nals(sample, 4).unwrap();
        h264_random_access(nals.into_iter())
    }

    /// 32-bit regression (docs/testing.md, "32-bit parser regressions"): run natively and on
    /// `wasm32-wasip1`, where `usize` is 32 bits. A payloadSize that reaches `u32::MAX`, every
    /// truncation and bit flip of a valid recovery point SEI, and the hang input inside a sample
    /// never panic or hang.
    #[test]
    fn hostile_lengths() {
        let hang = sei_size_u32_max();
        let r = std::panic::catch_unwind(|| sei_has_recovery_point(&hang));
        assert_eq!(r.ok(), Some(false), "the u32::MAX payload size ends the walk");
        let r = std::panic::catch_unwind(|| random_access(&avcc_sample(&[&hang])));
        assert_eq!(r.ok(), Some(false));

        let good = sei(&[(5, vec![0x11; 20]), (6, vec![0x80])]);
        assert!(sei_has_recovery_point(&good));
        let mut variants: Vec<Vec<u8>> = (0..good.len()).map(|n| good[..n].to_vec()).collect();
        for bit in 0..good.len() * 8 {
            let mut b = good.clone();
            b[bit / 8] ^= 0x80 >> (bit % 8);
            variants.push(b);
        }
        variants.push(vec![0x06; 64]);
        variants.push(vec![0xFF; 64]);
        for v in variants {
            assert!(std::panic::catch_unwind(|| sei_has_recovery_point(&v)).is_ok(), "panicked on {v:02x?}");
        }
    }

    #[test]
    fn an_idr_after_an_oversized_sei_is_still_a_random_access_point() {
        let hang = sei_size_u32_max();
        let idr: &[u8] = &[0x65, 0x88, 0x84, 0x00];
        let slice: &[u8] = &[0x41, 0x9a, 0x00];
        assert!(random_access(&avcc_sample(&[&hang, idr])), "the IDR after the SEI is found");
        assert!(!random_access(&avcc_sample(&[&hang, slice])), "a non-IDR slice is not a start");
    }

    /// An SEI NAL: header byte 0x06, then each `(type, payload)` message with its 0xFF-coded size.
    fn sei(messages: &[(usize, Vec<u8>)]) -> Vec<u8> {
        let mut n = vec![0x06];
        for (ty, payload) in messages {
            for mut v in [*ty, payload.len()] {
                while v >= 0xFF {
                    n.push(0xFF);
                    v -= 0xFF;
                }
                n.push(v as u8);
            }
            n.extend(payload);
        }
        n.push(0x80);
        n
    }

    #[test]
    fn recovery_point_reads_as_before() {
        assert!(sei_has_recovery_point(&sei(&[(6, vec![0x80])])));
        // recovery_frame_cnt above 0 is gradual refresh, not a seek point
        assert!(!sei_has_recovery_point(&sei(&[(6, vec![0x40])])));
        assert!(!sei_has_recovery_point(&sei(&[(5, vec![0x80; 20])])));
    }

    #[test]
    fn recovery_point_after_a_large_user_data_message_counts() {
        // 2 MiB of user data (no zero bytes, so no emulation prevention) before the recovery point
        let big = vec![0x11; 2 << 20];
        assert!(sei_has_recovery_point(&sei(&[(5, big), (6, vec![0x80])])));
    }

    #[test]
    fn a_recovery_point_needs_its_payload() {
        // the first payload bit is recovery_frame_cnt; a message too short to hold it is no
        // recovery point, even when the trailing bits that follow it start with a 1
        assert!(!sei_has_recovery_point(&[0x06, 0x06, 0x00, 0x80]));
        assert!(!sei_has_recovery_point(&[0x06, 0x06, 0x02, 0x80]));
        assert!(sei_has_recovery_point(&[0x06, 0x06, 0x01, 0x80, 0x80]));
    }

    /// The recovery point walk as it was, over a copy of the NAL with its emulation prevention
    /// bytes taken out: the walk in place must answer as it does.
    fn copying_walk(nal: &[u8]) -> bool {
        let mut b = Vec::new();
        let mut zeros = 0;
        for &x in nal.iter().skip(1) {
            if zeros >= 2 && x == 3 {
                zeros = 0;
                continue;
            }
            zeros = if x == 0 { zeros + 1 } else { 0 };
            b.push(x);
        }
        let read = |i: &mut usize| -> Option<usize> {
            let mut v = 0usize;
            loop {
                let x = *b.get(*i)?;
                *i += 1;
                v = v.checked_add(x as usize)?;
                if x != 0xFF {
                    return Some(v);
                }
            }
        };
        let mut i = 0;
        while b.len().saturating_sub(i) >= 2 {
            let (Some(ty), Some(size)) = (read(&mut i), read(&mut i)) else { return false };
            let Some(payload) = i.checked_add(size).and_then(|next| b.get(i..next)) else { return false };
            if ty == 6 && payload.first().is_some_and(|x| x & 0x80 != 0) {
                return true;
            }
            i += size;
        }
        false
    }

    #[test]
    fn the_walk_in_place_answers_as_the_copy_did() {
        // emulation prevention inside a size and inside a payload, a recovery point behind it,
        // and every truncation and bit flip of each
        let escaped = vec![0x06, 0x05, 0x04, 0x00, 0x00, 0x03, 0x01, 0x11, 0x06, 0x01, 0x80, 0x80];
        let plain = sei(&[(5, vec![0x11; 20]), (6, vec![0x80])]);
        let late = sei(&[(6, vec![]), (6, vec![0x80])]);
        for good in [escaped, plain, late] {
            let mut variants: Vec<Vec<u8>> = (0..=good.len()).map(|n| good[..n].to_vec()).collect();
            for bit in 0..good.len() * 8 {
                let mut b = good.clone();
                b[bit / 8] ^= 0x80 >> (bit % 8);
                variants.push(b);
            }
            for v in variants {
                assert_eq!(sei_has_recovery_point(&v), copying_walk(&v), "{v:02x?}");
            }
        }
    }

    #[test]
    fn units_walk_in_place_as_the_splitter_splits() {
        // empty units, a unit of each prefix width, every truncation, and widths out of range
        let three = avcc_sample(&[&[0x06, 0x05, 0x80], &[], &[0x65, 0x88, 0x84]]);
        let mut samples: Vec<(Vec<u8>, usize)> = (0..=three.len()).map(|n| (three[..n].to_vec(), 4)).collect();
        samples.extend([(vec![1, 0x65], 1), (vec![0, 2, 0x65, 0x88, 0, 0], 2), (vec![0, 0, 1, 0x41], 3), (vec![0xFF; 8], 4)]);
        samples.extend([(three.clone(), 0), (three.clone(), 5), (Vec::new(), 4), (Vec::new(), 0)]);
        for (s, width) in samples {
            assert_eq!(
                length_prefixed_units(&s, width).map(|u| u.collect::<Vec<_>>()),
                filmcraft_bitstream::length_prefixed_nals(&s, width).ok(),
                "{s:02x?} at width {width}"
            );
        }
    }

    #[test]
    fn a_size_past_the_end_ends_the_walk() {
        // millions of 0xFF size bytes: the size runs far past the NAL, and the walk stops there
        let mut n = vec![0x06, 0x05];
        n.extend(std::iter::repeat_n(0xFF, 3 << 20));
        n.extend([0x00, 0x06, 0x01, 0x80]);
        assert!(!sei_has_recovery_point(&n));
        assert!(!sei_has_recovery_point(&[0x06]));
        assert!(!sei_has_recovery_point(&[0x06, 0xFF, 0xFF]));
    }
}

#[cfg(test)]
mod disposable_tests {
    use super::{h264_disposable, hevc_disposable};

    /// A 4-byte length-prefixed sample of the given NAL units.
    fn sample(nals: &[&[u8]]) -> Vec<u8> {
        let mut v = Vec::new();
        for n in nals {
            v.extend_from_slice(&(n.len() as u32).to_be_bytes());
            v.extend_from_slice(n);
        }
        v
    }

    #[test]
    fn h264_non_reference_access_units() {
        // nal_ref_idc 0 slice (type 1), with an SEI (type 6) before it
        assert!(h264_disposable(&sample(&[&[0x06, 5, 1], &[0x01, 0x9a, 0]]), 4));
        // reference P slice (nal_ref_idc 2), IDR, mixed reference / non-reference slices
        assert!(!h264_disposable(&sample(&[&[0x41, 0x9a]]), 4));
        assert!(!h264_disposable(&sample(&[&[0x65, 0x88]]), 4));
        assert!(!h264_disposable(&sample(&[&[0x01, 0x9a], &[0x21, 0x9a]]), 4));
        // no slice at all, truncated data
        assert!(!h264_disposable(&sample(&[&[0x06, 5]]), 4));
        assert!(!h264_disposable(&[0, 0, 0, 9, 1], 4));
    }

    #[test]
    fn hevc_sub_layer_non_reference_pictures_of_the_top_layer() {
        let nal = |t: u8, tid1: u8| [t << 1, tid1, 0xaf];
        // TRAIL_N (0) at TemporalId 0 with one temporal layer
        assert!(hevc_disposable(&sample(&[&nal(39, 1), &nal(0, 1)]), 4, Some(0)));
        // TRAIL_R (1), CRA (21), IDR (19) are referenced
        for t in [1u8, 19, 21] {
            assert!(!hevc_disposable(&sample(&[&nal(t, 1)]), 4, Some(0)), "type {t}");
        }
        // RASL_N (8) at the top layer of two; at a lower layer it may be referenced
        assert!(hevc_disposable(&sample(&[&nal(8, 2)]), 4, Some(1)));
        assert!(!hevc_disposable(&sample(&[&nal(0, 1)]), 4, Some(1)));
        // unknown layering: never
        assert!(!hevc_disposable(&sample(&[&nal(0, 1)]), 4, None));
    }
}

#[cfg(test)]
mod hevc_convert_tests {
    use super::HevcDecoder;
    use craft_video::hevc::decode::{ChromaFormat, ColorInfo, Picture, Plane};
    use filmcraft_frame::{Chroma, PixelData};

    /// A 4x2 picture whose chroma planes are 2 samples wide and `chroma_height` rows high.
    fn picture(chroma: ChromaFormat, chroma_height: u32, wide: bool) -> Picture {
        let plane = |n: usize, v: u16| if wide { Plane::U16(vec![v; n]) } else { Plane::U8(vec![v as u8; n]) };
        let uv = 2 * chroma_height as usize;
        Picture {
            width: 4,
            height: 2,
            chroma_width: 2,
            chroma_height,
            chroma,
            bit_depth: if wide { 10 } else { 8 },
            bit_depth_chroma: if wide { 10 } else { 8 },
            y: plane(8, 64),
            u: plane(uv, 128),
            v: plane(uv, 128),
            y_stride: 4,
            uv_stride: 2,
            pts: 0,
            poc: 0,
            key: true,
            color: ColorInfo { full_range: false, primaries: 1, transfer: 1, matrix: 1 },
            sar: (1, 1),
            draft: false,
        }
    }

    fn chroma_of(data: &PixelData) -> Option<(Chroma, usize)> {
        match data {
            PixelData::Yuv8 { planes, chroma, .. } => Some((*chroma, planes[1].len())),
            PixelData::Yuv16 { planes, chroma, .. } => Some((*chroma, planes[1].len())),
            _ => None,
        }
    }

    #[test]
    fn frames_keep_the_decoded_chroma_sampling() {
        for wide in [false, true] {
            let f = HevcDecoder::convert(picture(ChromaFormat::C420, 1, wide));
            assert_eq!(chroma_of(&f.frame.data), Some((Chroma::C420, 2)), "4:2:0, 16-bit {wide}");
            let f = HevcDecoder::convert(picture(ChromaFormat::C422, 2, wide));
            assert_eq!(chroma_of(&f.frame.data), Some((Chroma::C422, 4)), "4:2:2, 16-bit {wide}");
        }
    }
}

use craft_video::raw_video::RawLayout;

/// Uncompressed AVI and QuickTime pixel layouts from the shared video library.
pub use craft_video::raw_video::RawFormat;

/// Uncompressed frame decoder retaining FilmCraft timing and color presentation.
pub struct RawVideoDecoder {
    layout: RawLayout,
    width: u32,
    height: u32,
    bottom_up: bool,
}
impl RawVideoDecoder {
    pub fn new(format: RawFormat, width: u32, height: u32, bottom_up: bool) -> Result<Self> {
        Self::with_layout(RawLayout::Opaque(format), width, height, bottom_up)
    }
    fn with_layout(layout: RawLayout, width: u32, height: u32, bottom_up: bool) -> Result<Self> {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err(CodecError::Unsupported(format!("{width}x{height} uncompressed video")));
        }
        Ok(Self { layout, width, height, bottom_up })
    }
    fn picture(&self, sample: &[u8]) -> Result<VideoFrame> {
        let pixels = self.layout.decode(self.width, self.height, self.bottom_up, sample).map_err(|e| match e {
            craft_video::raw_video::Error::UnsupportedDimensions => CodecError::Unsupported(format!("{}x{} uncompressed video", self.width, self.height)),
            craft_video::raw_video::Error::Truncated => {
                CodecError::Decode(format!("{} frame of {} bytes is too short for {}x{}", self.layout.label(), sample.len(), self.width, self.height))
            }
        })?;
        match pixels {
            craft_video::raw_video::RawPixels::Rgba(rgba) => Ok(VideoFrame::rgba8(self.width, self.height, rgba)),
            craft_video::raw_video::RawPixels::Yuv420(planes) => Ok(self.yuv(planes, filmcraft_frame::Chroma::C420)),
            craft_video::raw_video::RawPixels::Yuv422(planes) => Ok(self.yuv(planes, filmcraft_frame::Chroma::C422)),
        }
    }
    fn yuv(&self, planes: [Vec<u8>; 3], chroma: filmcraft_frame::Chroma) -> VideoFrame {
        use std::sync::Arc;
        let [y, u, v] = planes;
        VideoFrame {
            width: self.width,
            height: self.height,
            data: filmcraft_frame::PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma, alpha: None },
            color: vui_color(self.width, self.height, 2, 2, 2, false),
            par: (1, 1),
            pts: filmcraft_time::Tick::ZERO,
        }
    }
}

impl VideoDecoder for RawVideoDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        Ok(vec![DecodedFrame { pts, frame: self.picture(sample)?, draft: false }])
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        Vec::new()
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        self.layout.label()
    }
    fn intra_only(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod raw_video_tests {
    use super::*;
    use filmcraft_frame::{Chroma, PixelData};

    #[test]
    fn uncompressed_frames_keep_their_layout_and_timing() {
        let mut rgb = RawVideoDecoder::new(RawFormat::Bgrx32, 1, 1, false).unwrap();
        let out = rgb.decode(&[3, 2, 1, 0], 42).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pts, 42);
        assert!(matches!(out[0].frame.data, PixelData::Rgba8(_)), "{:?}", out[0].frame.data);
        let mut uyvy = RawVideoDecoder::new(RawFormat::Uyvy, 2, 1, false).unwrap();
        let f = &uyvy.decode(&[20, 10, 30, 11], 0).unwrap()[0].frame;
        assert!(matches!(&f.data, PixelData::Yuv8 { chroma: Chroma::C422, planes, .. } if planes[0].as_slice() == [10, 11]));
        let mut i420 = RawVideoDecoder::new(RawFormat::I420, 2, 2, false).unwrap();
        let f = &i420.decode(&[1, 2, 3, 4, 10, 20], 0).unwrap()[0].frame;
        assert!(matches!(&f.data, PixelData::Yuv8 { chroma: Chroma::C420, planes, .. } if planes[1].as_slice() == [10] && planes[2].as_slice() == [20]));
        assert!(uyvy.flush().is_empty());
        uyvy.reset();
    }

    #[test]
    fn uncompressed_errors_name_the_frame() {
        assert!(RawVideoDecoder::new(RawFormat::Gray8, 0, 1, false).is_err());
        let mut short = RawVideoDecoder::new(RawFormat::I420, 2, 2, false).unwrap();
        assert!(matches!(short.decode(&[1, 2], 0), Err(CodecError::Decode(m)) if m.contains("2 bytes is too short for 2x2")));
        let huge = RawVideoDecoder { layout: RawLayout::Opaque(RawFormat::Gray8), width: u32::MAX, height: 1, bottom_up: false };
        assert!(matches!(huge.picture(&[]), Err(CodecError::Unsupported(m)) if m.contains("uncompressed video")));
    }
}

/// Decode with FilmCraft's historical 1 GiB ProRes output-plane ceiling.
fn decode_prores_frame(sample: &[u8]) -> std::result::Result<craft_video::prores::Frame, craft_video::prores::Error> {
    let limits = craft_video::prores::DecodeLimits { max_pixels: u64::MAX, max_frame_bytes: 1 << 30 };
    craft_video::prores::decode_frame_with_limits(sample, &craft_video::prores::DecodeOptions::default(), &limits)
}

#[cfg(test)]
mod prores_resource_tests {
    use super::*;
    use craft_video::prores::{AlphaType, ChromaFormat, ColorInfo, FrameHeader, Interlace};

    fn header(width: u16, height: u16) -> Vec<u8> {
        let h = FrameHeader {
            header_size: 20,
            bitstream_version: 1,
            encoder_id: *b"test",
            width,
            height,
            chroma: ChromaFormat::Yuv444,
            interlace: Interlace::Progressive,
            aspect_ratio: 0,
            frame_rate_code: 0,
            color: ColorInfo::default(),
            alpha: AlphaType::Bits16,
            qmat_luma: [4; 64],
            qmat_chroma: [4; 64],
            luma_matrix_present: false,
            chroma_matrix_present: false,
        }
        .write();
        let size = 8 + h.len();
        let mut data = Vec::with_capacity(size);
        data.extend_from_slice(&(size as u32).to_be_bytes());
        data.extend_from_slice(b"icpf");
        data.extend_from_slice(&h);
        data
    }

    #[test]
    fn prores_decoder_preserves_the_one_gibibyte_plane_limit() {
        // 4:4:4 + 16-bit alpha: four u16 planes. This is 960,000,000 output bytes,
        // above craft-video's default 300 MiB but below FilmCraft's prior 1 GiB ceiling.
        let data = header(12_000, 10_000);
        assert!(matches!(decode_prores_frame(&data), Err(craft_video::prores::Error::Truncated)));
        assert!(matches!(
            craft_video::prores::decode_frame(&data),
            Err(craft_video::prores::Error::Invalid("frame dimensions exceed the decoder memory limit"))
        ));

        // 1,120,000,000 bytes is beyond the old ceiling and must fail before allocation.
        let too_large = header(14_000, 10_000);
        assert!(matches!(decode_prores_frame(&too_large), Err(craft_video::prores::Error::Invalid("frame dimensions exceed the decoder memory limit"))));
    }
}

#[cfg(test)]
mod prores_color_tests {
    use super::*;
    use filmcraft_color::Matrix;

    /// One black ProRes 422 HQ frame of `w`×`h` whose header signals the matrix `matrix` (ITU-T
    /// H.273 code point; 2 is unspecified) and leaves primaries and transfer unspecified.
    fn frame(w: u32, h: u32, matrix: u8) -> Vec<u8> {
        frame_with(w, h, craft_video::prores::ColorInfo { primaries: 2, transfer: 2, matrix })
    }

    /// One black ProRes 422 HQ frame of `w`×`h` whose header signals `color`.
    fn frame_with(w: u32, h: u32, color: craft_video::prores::ColorInfo) -> Vec<u8> {
        use craft_video::prores::{ChromaFormat, Encoder, EncoderConfig, Frame, Profile};
        let picture = Frame::new(w, h, ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
        let mut cfg = EncoderConfig::new(Profile::Hq, w, h);
        cfg.color = color;
        Encoder::with_config(cfg).encode(&picture).expect("encode")
    }

    /// The primaries a frame header states reach the frame (#5882): without a container colour
    /// tag they are all the renderer has to tell BT.2020 or P3 D65 SDR from Rec. 709.
    #[test]
    fn stated_primaries_are_kept() {
        use craft_video::prores::ColorInfo;
        use filmcraft_color::Primaries;
        for (primaries, want) in [(9, Primaries::Bt2020), (12, Primaries::P3D65), (1, Primaries::Bt709), (2, Primaries::Bt709)] {
            let decoded = ProResDecoder.decode(&frame_with(1280, 720, ColorInfo { primaries, transfer: 1, matrix: 1 }), 0).expect("decode");
            let color = decoded.first().map(|d| d.frame.color).expect("one frame");
            assert_eq!(color.primaries, want, "primaries code {primaries}");
        }
    }

    /// A frame header that leaves the matrix unspecified (ffmpeg's `prores_ks` without colour
    /// options) gets the matrix the stream info assumes for the frame's size, so an SD frame is
    /// BT.601 like its stream (#5709). A matrix the header states is kept at any size.
    #[test]
    fn unspecified_matrix_follows_the_frame_size() {
        for (w, h, code, want) in [
            (720, 480, 2, Matrix::Bt601),
            (720, 576, 2, Matrix::Bt601),
            (1280, 720, 2, Matrix::Bt709),
            (720, 480, 1, Matrix::Bt709),
            (1280, 720, 6, Matrix::Bt601),
        ] {
            let decoded = ProResDecoder.decode(&frame(w, h, code), 0).expect("decode");
            let color = decoded.first().map(|d| d.frame.color).expect("one frame");
            assert_eq!(color.matrix, want, "{w}x{h}, matrix code {code}");
            if code == 2 {
                assert_eq!(color.matrix, crate::stream_color::resolve(w, h, &[]).matrix, "{w}x{h}: the frame agrees with the stream info");
            }
        }
    }
}

/// FilmCraft's historical DNx ceiling: the decoded storage of a whole frame (the coded planes of
/// every coding unit plus the output picture) stays within 1 GiB. That covers 8K DNxHR 444 with
/// alpha (about 570 MB of 16-bit samples), which craft-video's default 256 MiB per-unit plane
/// budget would refuse.
const DNX_MAX_FRAME_BYTES: usize = 1 << 30;

/// Decode one DNx frame with craft-video, keeping FilmCraft's 1 GiB whole-frame limit.
fn decode_dnx_frame(sample: &[u8]) -> craft_video::dnx::Result<craft_video::dnx::Frame> {
    let h = craft_video::dnx::probe(sample)?;
    check_dnx_frame_budget(&h)?;
    craft_video::dnx::decode_frame_with(sample, &dnx_decode_options())
}

/// craft-video decode options with the per-unit plane budget raised to FilmCraft's frame ceiling
/// (the whole-frame check above is the binding limit).
fn dnx_decode_options() -> craft_video::dnx::DecodeOptions {
    craft_video::dnx::DecodeOptions { max_decoded_plane_bytes: DNX_MAX_FRAME_BYTES, ..Default::default() }
}

/// Reject a frame whose decoded storage would exceed [`DNX_MAX_FRAME_BYTES`] before anything is
/// allocated (the check the FilmCraft-local decoder ran on the first coding-unit header).
fn check_dnx_frame_budget(h: &craft_video::dnx::FrameHeader) -> craft_video::dnx::Result<()> {
    use craft_video::dnx::{ChromaFormat, Error};
    const TOO_BIG: Error = Error::Invalid("frame dimensions exceed the decoder memory limit");
    let field_coded = h.interlaced && !h.frame_encoding;
    let nw = h.mb_width() as usize;
    let (cw, ch) = match h.chroma {
        ChromaFormat::Yuv422 => (8, 16),
        ChromaFormat::Yuv420 => (8, 8),
        ChromaFormat::Yuv444 => (16, 16),
    };
    let ns = h.mb_rows as usize;
    let luma_rows = ns.checked_mul(16).ok_or(TOO_BIG)?;
    let chroma_rows = ns.checked_mul(ch).ok_or(TOO_BIG)?;
    let luma_plane = (nw * 16).checked_mul(luma_rows).ok_or(TOO_BIG)?;
    let chroma_plane = (nw * cw).checked_mul(chroma_rows).ok_or(TOO_BIG)?;
    let mut unit = chroma_plane.checked_mul(2).and_then(|n| n.checked_add(luma_plane)).ok_or(TOO_BIG)?;
    if h.alpha {
        unit = unit.checked_add(luma_plane).ok_or(TOO_BIG)?;
    }
    let units = if field_coded { 2 } else { 1 };
    let out_h = (h.lines as usize).checked_mul(units).ok_or(TOO_BIG)?;
    let luma = (h.width as usize).checked_mul(out_h).ok_or(TOO_BIG)?;
    let chroma = (h.chroma.chroma_width(h.width) as usize).checked_mul(h.chroma.chroma_height(out_h as u32) as usize).ok_or(TOO_BIG)?;
    let out = chroma.checked_mul(2).and_then(|n| n.checked_add(luma)).and_then(|n| if h.alpha { n.checked_add(luma) } else { Some(n) }).ok_or(TOO_BIG)?;
    let samples = unit.checked_mul(units).and_then(|n| n.checked_add(out)).ok_or(TOO_BIG)?;
    if samples.checked_mul(std::mem::size_of::<u16>()).is_none_or(|n| n > DNX_MAX_FRAME_BYTES) {
        return Err(TOO_BIG);
    }
    Ok(())
}

#[cfg(test)]
mod dnx_resource_tests {
    use super::*;
    use craft_video::dnx::{ChromaFormat, Encoder, Frame, FrameHeader, Profile, header};

    /// A header-only frame (scan-line offsets increasing, no payload) claiming the given raster.
    fn header_only(width: u32, lines: u32, alpha: bool) -> (FrameHeader, Vec<u8>) {
        let mut enc = Encoder::new(Profile::R444, 64, 64).unwrap();
        let d = enc.encode(&Frame::new(64, 64, ChromaFormat::Yuv444, 10, false)).unwrap();
        let mut h = craft_video::dnx::probe(&d).unwrap();
        h.width = width;
        h.lines = lines;
        h.mb_rows = lines.div_ceil(16);
        h.alpha = alpha;
        h.header_size = header::header_size_for(h.lines);
        let mut data = header::write(&h);
        let hs = data.len();
        for s in 0..h.mb_rows as usize {
            let o = header::SCAN_INDEX_OFFSET + 4 * s;
            data[o..o + 4].copy_from_slice(&(s as u32).to_be_bytes());
        }
        data.resize(hs + 4096, 0);
        (h, data)
    }

    #[test]
    fn dnx_decoder_keeps_the_one_gibibyte_frame_limit() {
        // Port of the FilmCraft-local `rejects_frames_over_the_memory_limit`: a 16384x16384 4:4:4
        // header with alpha is refused before any plane is allocated.
        let (_, big) = header_only(16384, 16384, true);
        assert!(craft_video::dnx::probe(&big).is_ok());
        let err = decode_dnx_frame(&big).unwrap_err().to_string();
        assert!(err.contains("memory limit"), "{err}");
    }

    #[test]
    fn dnx_budget_admits_8k_444_with_alpha() {
        // 8K DNxHR 444 with alpha is about 566 MB of decoded storage (one coding unit of four
        // 16-bit planes is about 283 MB): inside FilmCraft's 1 GiB ceiling, but above
        // craft-video's default per-unit budget, so the app must keep raising the shared limit.
        let (h, _) = header_only(8192, 4320, true);
        assert!(check_dnx_frame_budget(&h).is_ok());
        let unit_bytes = 8192 * 4320 * 4 * std::mem::size_of::<u16>();
        assert!(craft_video::dnx::DecodeOptions::default().max_decoded_plane_bytes < unit_bytes);
        assert!(dnx_decode_options().max_decoded_plane_bytes >= unit_bytes);
    }
}

#[cfg(test)]
mod config_fields_compat_tests {
    use super::{avcc_length_size, hvcc_length_size_and_tid};

    #[test]
    fn truncated_decoder_configuration_keeps_the_existing_defaults() {
        assert_eq!(avcc_length_size(&[]), 4);
        assert_eq!(avcc_length_size(&[0, 0, 0, 0, 1]), 2);
        assert_eq!(hvcc_length_size_and_tid(&[]), (4, None));
        let mut hvcc = [0; 22];
        hvcc[21] = (3 << 3) | 2;
        assert_eq!(hvcc_length_size_and_tid(&hvcc), (3, Some(2)));
    }
}
