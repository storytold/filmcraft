//! VideoToolbox (macOS) hardware H.264 and HEVC encoding.
//!
//! An FFI module of this crate (docs/adr/0001-platform-ffi.md): every `unsafe` block has a
//! `// SAFETY:` comment, no panic may unwind into VideoToolbox (the output callback runs under
//! `catch_unwind`), and every failure is a `Result` the caller answers by using the built-in
//! encoder instead.
//!
//! A compression session is created with a hardware encoder *required*, so a machine without one
//! is declined up front. Frame reordering (B-frames) is off, so compressed frames come out in
//! presentation order with decode time = presentation time.
//!
//! Pictures go in one of two ways ([`VtInput`]). On the RGB path ([`VtEncoder::with_rgba_input`],
//! [`VtEncoder::encode_rgba`]) the export's straight sRGB RGBA8 picture is copied into a `32BGRA`
//! pixel buffer tagged BT.709, and VideoToolbox converts it to the encoder's 4:2:0 itself, off the
//! export's encode thread: there the CPU conversion competed with the render of the next frames for
//! the thread pool and took longer than the hardware encode (20 ms a 1080p frame), leaving the
//! encoder waiting. On the planar path ([`VtEncoder::new`], [`VtEncoder::encode`]) pictures go in as
//! 8-bit 4:2:0 (NV12) pixel buffers filled from planar BT.709 limited-range Y'CbCr, the layout of
//! `filmcraft_export::rgba_to_yuv420_8`, so the colours match the built-in encoder's; it is the
//! fallback for a VideoToolbox that does not take RGB input. VideoToolbox encodes asynchronously;
//! its output callback (on a VideoToolbox thread) copies each compressed frame (length-prefixed NAL
//! units) into a queue that [`VtEncoder::encode_picture`] and [`VtEncoder::flush`] drain.
//!
//! The first frame is completed straight away: the parameter sets the container needs (SPS / PPS
//! for H.264, VPS / SPS / PPS and VideoToolbox's own `hvcC` record for HEVC) come with the first
//! compressed frame, and the muxer asks for them after the first group of frames.
//!
//! A hung encoder returns from no call, so each session lives on a thread of its own and [`VtEncoder`] waits for every
//! answer for a bounded time ([`watched`]).

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::{Mutex, PoisonError};

use objc2_core_foundation::{CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVAttachmentMode, CVImageBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferColorPrimariesKey, kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferTransferFunctionKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AllowOpenGOP, kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ColorPrimaries,
    kVTCompressionPropertyKey_DataRateLimits, kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_TransferFunction,
    kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, kVTCompressionPropertyKey_YCbCrMatrix, kVTProfileLevel_H264_Baseline_AutoLevel,
    kVTProfileLevel_H264_High_AutoLevel, kVTProfileLevel_H264_Main_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

/// The pixel format of the planar input path: biplanar Y + interleaved CbCr, video range.
const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
/// The pixel format of the RGB input path: 8-bit B, G, R, A bytes (`kCVPixelFormatType_32BGRA`).
const BGRA_8: u32 = u32::from_be_bytes(*b"BGRA");
/// Largest compressed frame accepted from the callback (a sanity cap on a size we do not control).
const MAX_FRAME_BYTES: usize = 256 << 20;
/// Largest picture the hardware encoder is asked for.
const MAX_SIDE: u32 = 8192;
/// A session that fails is replaced by a new one, but not twice within this many seconds of film.
const RESTART_SECONDS: u64 = 10;

/// What an encoder says when its export was cancelled while it waited for the hardware.
pub(crate) const CANCELLED: &str = "cancelled";

/// The codec of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtCodec {
    H264,
    Hevc,
}

/// H.264 and HEVC profiles VideoToolbox offers (the profile also picks the codec).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtProfile {
    Baseline,
    Main,
    High,
    /// HEVC Main: 8-bit 4:2:0.
    HevcMain,
}

impl VtProfile {
    pub fn codec(self) -> VtCodec {
        match self {
            VtProfile::Baseline | VtProfile::Main | VtProfile::High => VtCodec::H264,
            VtProfile::HevcMain => VtCodec::Hevc,
        }
    }
}

/// How the bitrate is controlled (kilobits per second).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtRate {
    /// Constant bitrate.
    Cbr { kbps: u32 },
    /// Average bitrate with a ceiling over one second.
    Vbr { target_kbps: u32, max_kbps: u32 },
}

/// The pixel format a session takes its pictures in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtInput {
    /// Biplanar 8-bit 4:2:0 (NV12), filled from planar Y'CbCr by [`VtEncoder::encode`].
    Nv12,
    /// 8-bit BGRA, filled from the export's straight RGBA8 picture by [`VtEncoder::encode_rgba`];
    /// VideoToolbox converts it to 4:2:0.
    Bgra,
}

/// What to encode and how. Times are in a timescale of `timescale` units per second, one frame
/// lasting `frame_duration` units (the frame rate's numerator and denominator).
#[derive(Clone, Debug)]
pub struct VtConfig {
    /// Picture size in luma samples: even, at most 8192 each way.
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
    pub frame_duration: u32,
    /// Frames between keyframes (every keyframe is an IDR picture).
    pub keyframe_interval: u32,
    /// The profile, which also says whether this is an H.264 or an HEVC session.
    pub profile: VtProfile,
    pub rate: VtRate,
}

/// One compressed frame in decoding order, which is presentation order (times in the config's timescale).
#[derive(Clone, Debug)]
pub struct VtPacket {
    /// Length-prefixed NAL units (4-byte lengths, as in an `avcC` / `hvcC` MP4 sample).
    pub data: Vec<u8>,
    pub key: bool,
    pub pts: i64,
    pub dts: i64,
}

/// The parameter sets of the stream (NAL units without length prefix), for the `avcC` / `hvcC` box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSets {
    /// HEVC only.
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    /// HEVC only: the `hvcC` record (HEVCDecoderConfigurationRecord) VideoToolbox wrote for the stream.
    pub hvcc: Option<Vec<u8>>,
}

/// One output-callback result.
enum Output {
    Packet(VtPacket),
    Failed(String),
}

/// State shared with the output callback (its `outputCallbackRefCon`). Boxed by the encoder and
/// kept alive until the session is invalidated.
struct Shared {
    codec: VtCodec,
    timescale: i64,
    out: Mutex<Vec<Output>>,
    params: Mutex<Option<ParamSets>>,
}

impl Shared {
    fn push(&self, o: Output) {
        self.out.lock().unwrap_or_else(PoisonError::into_inner).push(o);
    }
}

/// A compression session with its callback state. Dropping it completes the pending frames and
/// invalidates the session before the callback state is freed.
struct Session {
    session: CFRetained<VTCompressionSession>,
    /// Pointed to by the session's callback: must outlive `session`.
    shared: Box<Shared>,
}

// SAFETY: a VTCompressionSession and the CoreMedia / CoreVideo objects it uses may be used from
// any thread (Apple: "thread safe"); the encoder owning a `Session` is used by one thread at a time
// (`&mut self`), and the callback state is behind `Mutex`es.
unsafe impl Send for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is valid until released. Completing the frames lets any callback in
        // flight finish; invalidating guarantees none runs afterwards, so `shared` can be freed
        // when this function returns.
        unsafe {
            let _ = self.session.complete_frames(invalid_time());
            self.session.invalidate();
        }
    }
}

/// `kCMTimeInvalid`: "all pending frames" for `complete_frames`.
fn invalid_time() -> CMTime {
    CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 }
}

fn cm_time(value: i64, timescale: u32) -> CMTime {
    CMTime { value, timescale: timescale.min(i32::MAX as u32) as i32, flags: CMTimeFlags::Valid, epoch: 0 }
}

/// `t` in units of `1 / timescale` s, rounded to nearest; None for an invalid or non-numeric time.
fn ticks(t: CMTime, timescale: i64) -> Option<i64> {
    let (value, scale, flags) = (t.value, t.timescale, t.flags);
    if !flags.contains(CMTimeFlags::Valid) || flags.contains(CMTimeFlags::PositiveInfinity) || flags.contains(CMTimeFlags::NegativeInfinity) || scale <= 0 {
        return None;
    }
    let (num, den) = (i128::from(value) * i128::from(timescale), i128::from(scale));
    i64::try_from((2 * num + den).div_euclid(2 * den)).ok()
}

/// Whether length-prefixed NAL units hold a random access point: an IDR slice (nal_unit_type 5) in
/// H.264; a BLA, IDR or CRA slice (types 16 to 21) in HEVC.
fn is_sync(data: &[u8], codec: VtCodec) -> Result<bool, String> {
    let mut pos = 0usize;
    let mut key = false;
    while pos < data.len() {
        let len_bytes = data.get(pos..pos + 4).ok_or("truncated NAL length")?;
        let len = u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        pos += 4;
        let end = pos.checked_add(len).filter(|e| *e <= data.len()).ok_or("NAL unit longer than the frame")?;
        let header = *data.get(pos).ok_or("empty NAL unit")?;
        key |= match codec {
            VtCodec::H264 => header & 0x1f == 5,
            VtCodec::Hevc => (16..=21).contains(&((header >> 1) & 0x3f)),
        };
        pos = end;
    }
    Ok(key)
}

/// The `hvcC` record VideoToolbox wrote among the sample description extension atoms of an HEVC
/// format description (the container's own codec configuration, exactly as QuickTime writes it).
fn hvcc_record(format: &CMFormatDescription) -> Option<Vec<u8>> {
    // SAFETY: `format` is valid; the key is an immutable framework constant; the result is a
    // retained property list (or none).
    let atoms = unsafe { format.extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms) }?;
    let atoms = atoms.downcast::<CFDictionary>().ok()?;
    // SAFETY: CoreMedia documents this extension as a dictionary from four-character-code strings
    // to property lists; every CoreFoundation object is a `CFType`.
    let atoms: &CFDictionary<CFString, CFType> = unsafe { atoms.cast_unchecked() };
    let data = atoms.get(&CFString::from_str("hvcC"))?.downcast::<CFData>().ok()?;
    let bytes = data.to_vec();
    (!bytes.is_empty() && bytes.len() <= 65_535).then_some(bytes)
}

/// The parameter sets of the first compressed frame's format description: SPS / PPS for H.264,
/// VPS / SPS / PPS and the `hvcC` record for HEVC.
fn read_param_sets(sample: &CMSampleBuffer, codec: VtCodec) -> Result<ParamSets, String> {
    // SAFETY: `sample` is a valid sample buffer for the duration of the callback.
    let format = unsafe { sample.format_description() }.ok_or("compressed frame without a format description")?;
    let (mut vps, mut sps, mut pps) = (Vec::new(), Vec::new(), Vec::new());
    let (mut index, mut count) = (0usize, 1usize);
    while index < count && index < 16 {
        let (mut ptr, mut size, mut total, mut nal_len): (*const u8, usize, usize, c_int) = (std::ptr::null(), 0, 0, 0);
        // SAFETY: the out-pointers are valid for the call; the returned pointer is only read
        // while `format` (retained above) is alive.
        let status = unsafe {
            match codec {
                VtCodec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, index, &mut ptr, &mut size, &mut total, &mut nal_len),
                VtCodec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(&format, index, &mut ptr, &mut size, &mut total, &mut nal_len),
            }
        };
        if status != 0 {
            return Err(format!("cannot read the {codec:?} parameter sets ({status})"));
        }
        if nal_len != 4 {
            return Err(format!("unexpected NAL length size {nal_len}"));
        }
        count = total;
        if ptr.is_null() || size == 0 || size > 65_535 {
            return Err("empty or oversized parameter set".into());
        }
        // SAFETY: VideoToolbox returned `size` readable bytes at `ptr`, owned by `format`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
        match (codec, bytes.first()) {
            (VtCodec::H264, Some(b)) => match b & 0x1f {
                7 => sps.push(bytes),
                8 => pps.push(bytes),
                _ => {}
            },
            (VtCodec::Hevc, Some(b)) => match (b >> 1) & 0x3f {
                32 => vps.push(bytes),
                33 => sps.push(bytes),
                34 => pps.push(bytes),
                _ => {}
            },
            _ => {}
        }
        index += 1;
    }
    let complete = !sps.is_empty() && !pps.is_empty() && (codec == VtCodec::H264 || !vps.is_empty());
    if !complete {
        return Err("the format description lacks parameter sets".into());
    }
    let hvcc = if codec == VtCodec::Hevc { hvcc_record(&format) } else { None };
    Ok(ParamSets { vps, sps, pps, hvcc })
}

/// One compressed frame: its bytes, key flag and timestamps (and, once, the parameter sets).
fn read_packet(sample: &CMSampleBuffer, shared: &Shared) -> Result<VtPacket, String> {
    // SAFETY: `sample` is a valid sample buffer for the duration of the callback.
    let block = unsafe { sample.data_buffer() }.ok_or("compressed frame without data")?;
    // SAFETY: `block` is a valid block buffer (retained above).
    let len = unsafe { block.data_length() };
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(format!("compressed frame of {len} bytes"));
    }
    let mut data = vec![0u8; len];
    let dest = NonNull::new(data.as_mut_ptr().cast::<c_void>()).ok_or("empty frame buffer")?;
    // SAFETY: `dest` points to `len` writable bytes, the buffer's own length.
    let status = unsafe { block.copy_data_bytes(0, len, dest) };
    if status != 0 {
        return Err(format!("cannot copy a compressed frame ({status})"));
    }
    // SAFETY: valid sample buffer, see above.
    let (pts, dts) = unsafe { (sample.presentation_time_stamp(), sample.decode_time_stamp()) };
    let pts = ticks(pts, shared.timescale).ok_or("compressed frame without a presentation time")?;
    let dts = ticks(dts, shared.timescale).unwrap_or(pts);
    let key = is_sync(&data, shared.codec)?;
    {
        let mut params = shared.params.lock().unwrap_or_else(PoisonError::into_inner);
        if params.is_none() {
            *params = Some(read_param_sets(sample, shared.codec)?);
        }
    }
    Ok(VtPacket { data, key, pts, dts })
}

/// The output callback. Never unwinds: panics are caught and reported as a failed frame.
unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    if refcon.is_null() {
        return;
    }
    // SAFETY: `refcon` is the `Shared` the session was created with; it lives in a `Box` owned by
    // the `Session`, which invalidates the session (no more callbacks) before freeing it.
    let shared = unsafe { &*(refcon as *const Shared) };
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if status != 0 {
            return Output::Failed(format!("VideoToolbox encode error {status}"));
        }
        if flags.contains(VTEncodeInfoFlags::FrameDropped) {
            return Output::Failed("VideoToolbox dropped a frame".into());
        }
        let Some(sample) = NonNull::new(sample) else {
            return Output::Failed("VideoToolbox returned no data for a frame".into());
        };
        // SAFETY: VideoToolbox passes a valid sample buffer that stays alive for the duration of
        // the callback; we only borrow it here.
        let sample = unsafe { sample.as_ref() };
        match read_packet(sample, shared) {
            Ok(p) => Output::Packet(p),
            Err(e) => Output::Failed(e),
        }
    }));
    shared.push(result.unwrap_or_else(|_| Output::Failed("panic while reading a compressed frame".into())));
}

/// Unlocks a pixel buffer's base address when dropped.
struct Locked<'a>(&'a CVImageBuffer);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: `fill` locked the buffer with the same flags, and it is still alive (borrowed).
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags(0)) };
    }
}

/// One writable plane of a locked pixel buffer.
fn plane_mut<'l>(pb: &CVImageBuffer, _lock: &'l mut Locked<'_>, i: usize) -> Result<(&'l mut [u8], usize, usize, usize), String> {
    let base = CVPixelBufferGetBaseAddressOfPlane(pb, i) as *mut u8;
    let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, i);
    let (width, height) = (CVPixelBufferGetWidthOfPlane(pb, i), CVPixelBufferGetHeightOfPlane(pb, i));
    if base.is_null() || stride == 0 || height == 0 {
        return Err(format!("plane {i} of the input buffer is not mapped"));
    }
    let len = stride.checked_mul(height).ok_or("plane size overflows")?;
    // SAFETY: the buffer's base address is locked for writing while `_lock` lives and the returned
    // slice borrows it ('l); CoreVideo maps `bytes_per_row * height` bytes from each plane's base.
    let data = unsafe { std::slice::from_raw_parts_mut(base, len) };
    Ok((data, stride, width, height))
}

/// Copy planar Y / U / V (`w`×`h` luma, `⌈w/2⌉`×`⌈h/2⌉` chroma, tightly packed) into an NV12 buffer.
fn fill(pb: &CVImageBuffer, w: usize, h: usize, y: &[u8], u: &[u8], v: &[u8]) -> Result<(), String> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if y.len() < w * h || u.len() < cw * ch || v.len() < cw * ch {
        return Err("the Y'CbCr planes are smaller than the picture".into());
    }
    // SAFETY: `pb` is a valid pixel buffer (the caller holds it retained).
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags(0)) } != 0 {
        return Err("cannot lock the input buffer".into());
    }
    let mut lock = Locked(pb);
    let (luma, ls, lw, lh) = plane_mut(pb, &mut lock, 0)?;
    if lw < w || lh < h || ls < w {
        return Err("the input buffer's luma plane is smaller than the picture".into());
    }
    for (row, src) in luma.chunks_mut(ls).zip(y.chunks_exact(w)).take(h) {
        row[..w].copy_from_slice(src);
    }
    let (chroma, cs, cpw, cph) = plane_mut(pb, &mut lock, 1)?;
    if cpw < cw || cph < ch || cs < cw * 2 {
        return Err("the input buffer's chroma plane is smaller than the picture".into());
    }
    for ((row, us), vs) in chroma.chunks_mut(cs).zip(u.chunks_exact(cw)).zip(v.chunks_exact(cw)).take(ch) {
        for ((pair, &cb), &cr) in row.as_chunks_mut::<2>().0.iter_mut().zip(us).zip(vs) {
            pair[0] = cb;
            pair[1] = cr;
        }
    }
    drop(lock);
    Ok(())
}

/// Copy a straight RGBA8 picture (`w`×`h`, tightly packed) into a BGRA buffer, swapping R and B.
fn fill_bgra(pb: &CVImageBuffer, w: usize, h: usize, rgba: &[u8]) -> Result<(), String> {
    let row_bytes = w.checked_mul(4).ok_or("picture width overflows")?;
    if rgba.len() < row_bytes.checked_mul(h).ok_or("picture size overflows")? {
        return Err("the RGBA picture is smaller than its size".into());
    }
    // SAFETY: `pb` is a valid pixel buffer (the caller holds it retained).
    if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags(0)) } != 0 {
        return Err("cannot lock the input buffer".into());
    }
    let lock = Locked(pb);
    let base = CVPixelBufferGetBaseAddress(pb) as *mut u8;
    let stride = CVPixelBufferGetBytesPerRow(pb);
    if base.is_null() || stride < row_bytes || CVPixelBufferGetWidth(pb) < w || CVPixelBufferGetHeight(pb) < h {
        return Err("the input buffer is smaller than the picture".into());
    }
    let len = stride.checked_mul(h).ok_or("buffer size overflows")?;
    // SAFETY: the buffer's base address is locked for writing while `lock` lives and the slice is
    // only used before it is dropped; CoreVideo maps `bytes_per_row * height` bytes from the base,
    // of which `len` covers the `h` rows written.
    let dst = unsafe { std::slice::from_raw_parts_mut(base, len) };
    for (row, src) in dst.chunks_mut(stride).zip(rgba.chunks_exact(row_bytes)).take(h) {
        for (d, s) in row[..row_bytes].as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            *d = [s[2], s[1], s[0], s[3]];
        }
    }
    drop(lock);
    Ok(())
}

/// A session and everything that goes with it, on the session's own thread ([`watched`]).
struct Core {
    session: Session,
    config: VtConfig,
    input: VtInput,
    pool: Option<CFRetained<CVPixelBufferPool>>,
    /// Pictures submitted so far.
    submitted: u64,
    /// Pictures the present session was given.
    session_frames: u64,
    /// The pictures that no compressed frame has answered yet: what a new session is given again. A few at most, as
    /// many as the encoder holds back.
    unanswered: VecDeque<(u64, CFRetained<CVImageBuffer>)>,
    /// A compressed frame has come out.
    delivered: bool,
    /// The pictures at which a new session took over, not yet told ([`VtEncoder::take_restarts`]).
    restarts: Vec<u64>,
    restarted_at: Option<u64>,
    /// [`VtEncoder::stopped_at`].
    stopped_at: Option<u64>,
    /// Test only: the pictures whose compressed frame is taken for a failure, once each, in order.
    #[cfg(test)]
    faults: Vec<u64>,
}

/// What the caller keeps of the session, brought up to date by every answer.
struct Told {
    pool: Option<Passed<CVPixelBufferPool>>,
    /// Asked for until known: they are the same for the whole stream.
    params: Option<ParamSets>,
    submitted: u64,
    restarts: Vec<u64>,
    stopped_at: Option<u64>,
}

/// A new [`Core`], its pixel buffer pool and the attributes of its source buffers.
type OpenedCore = (Core, Option<CFRetained<CVPixelBufferPool>>, CFRetained<CFDictionary<CFString, CFType>>);

/// A CoreVideo object on its way to or from the session's thread.
struct Passed<T: ?Sized>(CFRetained<T>);

// SAFETY: CoreVideo pixel buffers may be retained, released and handed from one thread to another. A buffer is filled
// before it is passed and not written afterwards.
unsafe impl Send for Passed<CVImageBuffer> {}

// SAFETY: CoreVideo pixel buffer pools are thread-safe.
unsafe impl Send for Passed<CVPixelBufferPool> {}

impl<T: ?Sized> Passed<T> {
    fn into_inner(self) -> CFRetained<T> {
        self.0
    }
}

/// The source buffer attributes, made with the session.
struct Attributes(CFRetained<CFDictionary<CFString, CFType>>);

// SAFETY: a CoreFoundation dictionary that is never mutated after creation may be used from any thread.
unsafe impl Send for Attributes {}

/// A hardware H.264 or HEVC encoder: feed pictures, collect compressed frames (in presentation
/// order, which is decoding order since nothing is reordered).
///
/// Every call that reaches the hardware waits for its answer for a bounded time and hears the cancel of the export it
/// works for. After an answer that did not come, every later call fails.
pub struct VtEncoder {
    core: Watched<Core>,
    config: VtConfig,
    input: VtInput,
    pool: Option<CFRetained<CVPixelBufferPool>>,
    attrs: CFRetained<CFDictionary<CFString, CFType>>,
    uses_hardware: bool,
    /// Asked for until known: they are the same for the whole stream.
    params: Option<ParamSets>,
    submitted: u64,
    restarts: Vec<u64>,
    stopped_at: Option<u64>,
}

// SAFETY: the dictionary of source buffer attributes is never mutated after creation and CoreFoundation dictionaries and
// CoreVideo pixel buffer pools are thread-safe; the session is on a thread of its own, reached by messages; the encoder
// is used by one thread at a time (`&mut self`), so moving it to another thread (the export job's) is sound.
unsafe impl Send for VtEncoder {}

/// The data folder the watchdog leaves its note in ([`marker`]).
static NOTE_FOLDER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Called once, before any session: where the note of a hung encoder lives. One left in this boot of the Mac refuses
/// every session of this run.
pub(crate) fn heed_note(folder: &std::path::Path) {
    let folder = NOTE_FOLDER.get_or_init(|| folder.to_path_buf());
    if folder.join(marker::NAME).symlink_metadata().is_ok()
        && let Some(boot) = marker::boot_id()
    {
        marker::heed(&watched::HARDWARE, folder, &boot);
    }
}

/// What the app's watchdog does once: tell the process, and leave the note for the next start of the app.
fn encoder_hung() {
    filmcraft_export::note_hardware_silent();
    if let (Some(folder), Some(boot)) = (NOTE_FOLDER.get(), marker::boot_id())
        && let Err(why) = marker::leave(folder, &boot)
    {
        log::warn!("could not note that the video encoder stopped answering: {why}");
    }
}

/// Why there is no answer, in the words of the export.
fn silent(why: Silent) -> String {
    match why {
        Silent::Hung => filmcraft_export::HARDWARE_SILENT.into(),
        Silent::Cancelled => CANCELLED.into(),
        Silent::Busy => filmcraft_export::HARDWARE_BUSY.into(),
        Silent::Gone => "the hardware encoder's thread ended".into(),
    }
}

fn set_bool(session: &VTCompressionSession, key: &CFString, on: bool) -> i32 {
    set_value(session, key, CFBoolean::new(on).as_ref())
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// `kVTCompressionPropertyKey_ConstantBitRate`, or `None` on a macOS that does not have it.
///
/// The key exists from macOS 13. Naming it as a linked symbol makes dyld refuse to start the whole
/// app on macOS 11 and 12 ("Symbol not found"), although the encoder already falls back to an
/// average bitrate when the key is unavailable. So it is looked up at run time instead.
fn constant_bitrate_key() -> Option<&'static CFString> {
    // `RTLD_DEFAULT` on macOS: search every image loaded into the process, VideoToolbox included.
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
    const NAME: &CStr = c"kVTCompressionPropertyKey_ConstantBitRate";
    // SAFETY: `NAME` is a valid NUL-terminated string; `dlsym` only reads it.
    let symbol = unsafe { dlsym(RTLD_DEFAULT, NAME.as_ptr()) };
    let slot = NonNull::new(symbol)?.cast::<*const CFString>();
    // SAFETY: the symbol is a `CFStringRef` constant exported by VideoToolbox, so `slot` points at a
    // pointer to an immutable CFString that lives as long as the framework stays loaded (the whole
    // process); it is read once and never written.
    unsafe { slot.read().as_ref() }
}

/// Test only: the name of every property any session of this process was told.
#[cfg(test)]
static PROPERTIES_SET: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());

/// The only place a property of a session is set.
fn set_value(session: &VTCompressionSession, key: &CFString, value: &CFType) -> i32 {
    #[cfg(test)]
    PROPERTIES_SET.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_string());
    // SAFETY: the session is valid, `key` is a framework constant and `value` a live CF object.
    unsafe { VTSessionSetProperty(session.as_ref(), key, Some(value)) }
}

/// Fail with the property's name when VideoToolbox refuses it.
fn require(status: i32, what: &str) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("VideoToolbox refused {what} ({status})")) }
}

impl VtEncoder {
    /// Create a session that takes planar Y'CbCr pictures ([`VtEncoder::encode`]), or say why
    /// hardware encoding is not used for this configuration.
    pub fn new(config: VtConfig) -> Result<VtEncoder, String> {
        Self::with_input(config, VtInput::Nv12)
    }

    /// Create a session that takes the export's RGBA pictures as they are ([`VtEncoder::encode_rgba`]):
    /// VideoToolbox converts them to 4:2:0 itself, so the export's encode thread only copies. Whether
    /// this VideoToolbox converts RGB is known from the first picture, not from creating the session:
    /// `hardware_encode` replaces a session that refuses it with a planar one ([`VtEncoder::new`]).
    pub fn with_rgba_input(config: VtConfig) -> Result<VtEncoder, String> {
        Self::with_input(config, VtInput::Bgra)
    }

    /// A new session for `config` on a thread of its own, its pictures taken as `input` says.
    fn with_input(config: VtConfig, input: VtInput) -> Result<VtEncoder, String> {
        let mut core = Watched::<Core>::start(&watched::HARDWARE, watched::LIMITS).map_err(silent)?;
        let asked = config.clone();
        let (pool, attrs, uses_hardware) = core
            .call(move |slot| {
                let (session, pool, attrs) = Core::open(asked, input)?;
                let answer = (pool.map(Passed), Attributes(attrs), session.uses_hardware());
                *slot = Some(session);
                Ok::<_, String>(answer)
            })
            .map_err(silent)??;
        Ok(VtEncoder {
            core,
            config,
            input,
            pool: pool.map(Passed::into_inner),
            attrs: attrs.0,
            uses_hardware,
            params: None,
            submitted: 0,
            restarts: Vec::new(),
            stopped_at: None,
        })
    }

    /// Run `job` on the session's thread, wait for it and take over what it says about the session.
    fn on<R: Send + 'static>(&mut self, job: impl FnOnce(&mut Core) -> Result<R, String> + Send + 'static) -> Result<R, String> {
        let need_params = self.params.is_none();
        let answer = self.core.call(move |slot| slot.as_mut().map(|core| (job(core), core.tell(need_params))));
        let (result, told) = answer.map_err(silent)?.ok_or("there is no hardware session")?;
        self.pool = told.pool.map(Passed::into_inner);
        self.params = self.params.take().or(told.params);
        self.submitted = told.submitted;
        self.restarts.extend(told.restarts);
        self.stopped_at = told.stopped_at;
        result
    }

    /// Whether VideoToolbox says this session runs on a hardware encoder. The session is created
    /// with one required, so it should always hold; asking (and testing it) means a requirement
    /// dropped by accident could never turn into a silent software encode.
    pub fn uses_hardware(&self) -> bool {
        self.uses_hardware
    }

    /// The configuration this encoder was created with.
    pub fn config(&self) -> &VtConfig {
        &self.config
    }

    /// The stream's parameter sets, known once the first compressed frame came out.
    pub fn parameter_sets(&self) -> Option<ParamSets> {
        self.params.clone()
    }

    /// Test only: an encoder whose thread holds no session, watched by the test's own `health`.
    #[cfg(test)]
    fn made_up(health: &'static watched::Health, limits: watched::Limits, config: VtConfig) -> Result<VtEncoder, String> {
        Ok(VtEncoder {
            core: Watched::start(health, limits).map_err(silent)?,
            config,
            input: VtInput::Bgra,
            pool: None,
            attrs: CFDictionary::<CFString, CFType>::from_slices(&[], &[]),
            uses_hardware: true,
            params: None,
            submitted: 0,
            restarts: Vec::new(),
            stopped_at: None,
        })
    }

    /// An input buffer in the session's pixel format (from its pool when it has one).
    fn new_buffer(&self) -> Result<CFRetained<CVImageBuffer>, String> {
        let mut raw: *mut CVImageBuffer = std::ptr::null_mut();
        let status = match &self.pool {
            // SAFETY: the pool is valid and `raw` is a valid out-pointer.
            Some(pool) => unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut raw)) },
            // SAFETY: `attrs` is a valid dictionary of CF types and `raw` a valid out-pointer.
            None => unsafe {
                CVPixelBufferCreate(
                    None,
                    self.config.width as usize,
                    self.config.height as usize,
                    match self.input {
                        VtInput::Nv12 => NV12_VIDEO,
                        VtInput::Bgra => BGRA_8,
                    },
                    Some(self.attrs.as_ref()),
                    NonNull::from(&mut raw),
                )
            },
        };
        let raw = NonNull::new(raw).filter(|_| status == 0).ok_or_else(|| format!("cannot allocate an input buffer ({status})"))?;
        // SAFETY: both creation functions return the buffer retained (+1).
        Ok(unsafe { CFRetained::from_raw(raw) })
    }

    /// Submit picture number `index` (planar BT.709 limited-range Y'CbCr, tightly packed) to a
    /// planar session ([`VtEncoder::new`]) and return the compressed frames that came out meanwhile.
    pub fn encode(&mut self, index: u64, y: &[u8], u: &[u8], v: &[u8]) -> Result<Vec<VtPacket>, String> {
        if self.input != VtInput::Nv12 {
            return Err("this session takes RGBA pictures, not Y'CbCr planes".into());
        }
        let buffer = self.new_buffer()?;
        fill(&buffer, self.config.width as usize, self.config.height as usize, y, u, v)?;
        self.encode_picture(index, buffer)
    }

    /// Submit picture number `index` (the export's straight RGBA8 picture, `width × height × 4`
    /// bytes, tightly packed) to an RGB session ([`VtEncoder::with_rgba_input`]) and return the
    /// compressed frames that came out meanwhile, with the time the copy into the input buffer
    /// took (the CPU's whole share of the conversion; VideoToolbox does the rest). The buffer is
    /// tagged BT.709 primaries and transfer, like the stream, so VideoToolbox applies no transfer
    /// conversion: only the session's BT.709 matrix to limited-range 4:2:0, as the planar path does
    /// on the CPU.
    pub fn encode_rgba(&mut self, index: u64, rgba: &[u8]) -> Result<(Vec<VtPacket>, std::time::Duration), String> {
        if self.input != VtInput::Bgra {
            return Err("this session takes Y'CbCr planes, not RGBA pictures".into());
        }
        let t = std::time::Instant::now();
        let buffer = self.new_buffer()?;
        fill_bgra(&buffer, self.config.width as usize, self.config.height as usize, rgba)?;
        // SAFETY: reading immutable framework constants.
        let (primaries_key, transfer_key, primaries, transfer): (&CFString, &CFString, &CFString, &CFString) = unsafe {
            (
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferColorPrimaries_ITU_R_709_2,
                kCVImageBufferTransferFunction_ITU_R_709_2,
            )
        };
        // SAFETY: `buffer` is a valid pixel buffer we hold retained; the keys are framework
        // constants and the values the CFStrings CoreVideo documents for them.
        unsafe {
            buffer.set_attachment(primaries_key, primaries.as_ref(), CVAttachmentMode::ShouldPropagate);
            buffer.set_attachment(transfer_key, transfer.as_ref(), CVAttachmentMode::ShouldPropagate);
        }
        let copied = t.elapsed();
        Ok((self.encode_picture(index, buffer)?, copied))
    }

    /// The format pictures go in as.
    pub fn input(&self) -> VtInput {
        self.input
    }

    /// Pictures submitted so far.
    pub fn submitted(&self) -> u64 {
        self.submitted
    }

    /// Hand a filled input buffer to the session as picture number `index` and return the compressed frames that came
    /// out meanwhile ([`Core::encode_picture`]).
    fn encode_picture(&mut self, index: u64, buffer: CFRetained<CVImageBuffer>) -> Result<Vec<VtPacket>, String> {
        let buffer = Passed(buffer);
        self.on(move |core| core.encode_picture(index, &buffer.into_inner()))
    }

    /// Finish every pending frame and return them.
    pub fn flush(&mut self) -> Result<Vec<VtPacket>, String> {
        self.on(Core::flush)
    }

    /// The pictures at which a new session took over since this was last asked.
    pub fn take_restarts(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.restarts)
    }

    /// The picture at which the hardware failed for good, once a call has failed for that.
    pub fn stopped_at(&self) -> Option<u64> {
        self.stopped_at
    }

    /// Test only: let these pictures fail ([`Core::faults`]).
    #[cfg(test)]
    fn fail_at(&mut self, pictures: Vec<u64>) {
        self.on(move |core| {
            core.faults = pictures;
            Ok(())
        })
        .expect("the session answers");
    }
}

impl Core {
    /// A new session for `config`, its pictures taken as `input` says, its buffer pool and the attributes of its source
    /// buffers.
    fn open(config: VtConfig, input: VtInput) -> Result<OpenedCore, String> {
        let (w, h) = (config.width, config.height);
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
            return Err(format!("picture size {w}x{h}"));
        }
        if !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            // 4:2:0 video crops in units of two samples: an odd size would come out one sample smaller
            return Err(format!("odd picture size {w}x{h}"));
        }
        if config.timescale == 0 || config.frame_duration == 0 || config.timescale > i32::MAX as u32 {
            return Err("invalid frame rate".into());
        }
        let codec = config.profile.codec();
        let shared = Box::new(Shared { codec, timescale: i64::from(config.timescale), out: Mutex::new(Vec::new()), params: Mutex::new(None) });

        // SAFETY: reading immutable framework constants.
        let require_key: &CFString = unsafe { kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[require_key], &[CFBoolean::new(true).as_ref()]);

        let pixel_format = match input {
            VtInput::Nv12 => NV12_VIDEO,
            VtInput::Bgra => BGRA_8,
        };
        let (pf, cw, ch) = (CFNumber::new_i32(pixel_format as i32), CFNumber::new_i32(w as i32), CFNumber::new_i32(h as i32));
        let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        // SAFETY: reading immutable framework constants.
        let (pf_key, w_key, h_key, io_key): (&CFString, &CFString, &CFString, &CFString) =
            unsafe { (kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey) };
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[pf_key, w_key, h_key, io_key], &[pf.as_ref(), cw.as_ref(), ch.as_ref(), io.as_ref()]);

        let mut out: *mut VTCompressionSession = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call (VideoToolbox copies what it keeps); the
        // callback's refcon points into `shared`, which the returned `Session` keeps alive until
        // the session is invalidated.
        let status = unsafe {
            VTCompressionSession::create(
                None,
                w as i32,
                h as i32,
                match codec {
                    VtCodec::H264 => kCMVideoCodecType_H264,
                    VtCodec::Hevc => kCMVideoCodecType_HEVC,
                },
                Some(spec.as_ref()),
                Some(attrs.as_ref()),
                None,
                Some(output_callback),
                &*shared as *const Shared as *mut c_void,
                NonNull::from(&mut out),
            )
        };
        let session = NonNull::new(out).filter(|_| status == 0).ok_or_else(|| format!("VTCompressionSessionCreate failed ({status})"))?;
        // SAFETY: a created session is returned retained (+1); `CFRetained` takes that reference over.
        let session = Session { session: unsafe { CFRetained::from_raw(session) }, shared };
        Self::configure(&session.session, &config)?;
        // SAFETY: the session is valid. Preparing allocates the encoder's resources now, so a
        // configuration the hardware cannot take fails here and not on the first frame.
        require(unsafe { session.session.prepare_to_encode_frames() }, "to prepare the encoder")?;
        // SAFETY: the session is valid; the pool (if any) is returned retained.
        let pool = unsafe { session.session.pixel_buffer_pool() };
        let core = Core {
            session,
            config,
            input,
            pool: pool.clone(),
            submitted: 0,
            session_frames: 0,
            unanswered: VecDeque::new(),
            delivered: false,
            restarts: Vec::new(),
            restarted_at: None,
            stopped_at: None,
            #[cfg(test)]
            faults: Vec::new(),
        };
        Ok((core, pool, attrs))
    }

    fn configure(session: &VTCompressionSession, c: &VtConfig) -> Result<(), String> {
        // SAFETY: reading immutable framework constants.
        let (profile_key, profile) = unsafe {
            (
                kVTCompressionPropertyKey_ProfileLevel,
                match c.profile {
                    VtProfile::Baseline => kVTProfileLevel_H264_Baseline_AutoLevel,
                    VtProfile::Main => kVTProfileLevel_H264_Main_AutoLevel,
                    VtProfile::High => kVTProfileLevel_H264_High_AutoLevel,
                    VtProfile::HevcMain => kVTProfileLevel_HEVC_Main_AutoLevel,
                },
            )
        };
        require(set_value(session, profile_key, profile.as_ref()), "the profile")?;
        // SAFETY: reading immutable framework constants.
        let (realtime, reorder, open_gop) =
            unsafe { (kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AllowOpenGOP) };
        require(set_bool(session, realtime, false), "offline encoding")?;
        // No B-frames: on real 1080p footage the hardware encoder's quality is the same with and
        // without them (±0.3 dB at equal bitrate), the bitrate lands closer to the target, and
        // decode and presentation order coincide, so the muxer needs no composition offsets or edit list.
        require(set_bool(session, reorder, false), "frame reordering")?;
        // closed GOPs: every keyframe is an IDR picture, so every MP4 sync sample is a clean seek point
        let _ = set_bool(session, open_gop, false);

        let keyint = c.keyframe_interval.clamp(1, i32::MAX as u32) as i32;
        // SAFETY: reading an immutable framework constant.
        let keyint_key = unsafe { kVTCompressionPropertyKey_MaxKeyFrameInterval };
        require(set_value(session, keyint_key, CFNumber::new_i32(keyint).as_ref()), "the keyframe interval")?;
        // SAFETY: reading an immutable framework constant.
        let fps_key = unsafe { kVTCompressionPropertyKey_ExpectedFrameRate };
        let fps = f64::from(c.timescale) / f64::from(c.frame_duration);
        let _ = set_value(session, fps_key, CFNumber::new_f64(fps).as_ref());

        // SAFETY: reading immutable framework constants.
        let (avg_key, limits_key) = unsafe { (kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_DataRateLimits) };
        let cbr_key = constant_bitrate_key();
        let bps = |kbps: u32| i32::try_from(u64::from(kbps).saturating_mul(1000)).unwrap_or(i32::MAX);
        match c.rate {
            VtRate::Cbr { kbps } => {
                // true constant bitrate where the OS offers it (macOS 13+); otherwise an average
                // with a one-second ceiling at the same rate
                if cbr_key.is_none_or(|key| set_value(session, key, CFNumber::new_i32(bps(kbps)).as_ref()) != 0) {
                    require(set_value(session, avg_key, CFNumber::new_i32(bps(kbps)).as_ref()), "the bitrate")?;
                    let limits = CFArray::<CFType>::from_objects(&[CFNumber::new_i32(bps(kbps) / 8).as_ref(), CFNumber::new_f64(1.0).as_ref()]);
                    let _ = set_value(session, limits_key, limits.as_ref());
                }
            }
            VtRate::Vbr { target_kbps, max_kbps } => {
                require(set_value(session, avg_key, CFNumber::new_i32(bps(target_kbps)).as_ref()), "the bitrate")?;
                let limits =
                    CFArray::<CFType>::from_objects(&[CFNumber::new_i32(bps(max_kbps.max(target_kbps)) / 8).as_ref(), CFNumber::new_f64(1.0).as_ref()]);
                let _ = set_value(session, limits_key, limits.as_ref());
            }
        }

        // BT.709, like the pictures we convert: written to the stream's VUI
        // SAFETY: reading immutable framework constants.
        let (pk, tk, mk, pv, tv, mv): (&CFString, &CFString, &CFString, &CFString, &CFString, &CFString) = unsafe {
            (
                kVTCompressionPropertyKey_ColorPrimaries,
                kVTCompressionPropertyKey_TransferFunction,
                kVTCompressionPropertyKey_YCbCrMatrix,
                kCVImageBufferColorPrimaries_ITU_R_709_2,
                kCVImageBufferTransferFunction_ITU_R_709_2,
                kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            )
        };
        let _ = set_value(session, pk, pv.as_ref());
        let _ = set_value(session, tk, tv.as_ref());
        let _ = set_value(session, mk, mv.as_ref());
        Ok(())
    }

    /// What VideoToolbox says of [`VtEncoder::uses_hardware`].
    fn uses_hardware(&self) -> bool {
        // SAFETY: reading an immutable framework constant.
        let key: &CFString = unsafe { kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder };
        let mut value: *mut CFType = std::ptr::null_mut();
        // SAFETY: the session is valid and `value` is a valid out-pointer for the CFTypeRef the
        // property is copied to (returned retained, +1); it stays null when the call fails.
        let status = unsafe { VTSessionCopyProperty(self.session.session.as_ref(), key, None, (&raw mut value).cast()) };
        let Some(value) = NonNull::new(value).filter(|_| status == 0) else { return false };
        // SAFETY: a copied property is returned retained (+1); `CFRetained` takes that reference over.
        let value = unsafe { CFRetained::from_raw(value) };
        value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool)
    }

    /// What the caller keeps of the session.
    fn tell(&mut self, need_params: bool) -> Told {
        Told {
            pool: self.pool.clone().map(Passed),
            params: if need_params { self.parameter_sets() } else { None },
            submitted: self.submitted,
            restarts: std::mem::take(&mut self.restarts),
            stopped_at: self.stopped_at,
        }
    }

    /// Submit a filled input buffer as picture number `index` and return the compressed frames
    /// that came out meanwhile.
    ///
    /// A session that fails is replaced once by a new one, which is given every picture not yet answered, the first of
    /// them as a key frame ([`VtEncoder::take_restarts`]). Where that cannot be done the call fails, and
    /// [`VtEncoder::stopped_at`] says at which picture.
    fn encode_picture(&mut self, index: u64, buffer: &CVImageBuffer) -> Result<Vec<VtPacket>, String> {
        // SAFETY: the buffer is a live CoreVideo object; retaining it keeps the pool from handing it out again.
        let kept = unsafe { CFRetained::retain(NonNull::from(buffer)) };
        self.unanswered.push_back((index, kept));
        self.submitted += 1;
        let given = self.submit(index, buffer);
        self.collect(given, index)
    }

    /// Hand picture number `index` to the present session.
    fn submit(&mut self, index: u64, buffer: &CVImageBuffer) -> Result<(), String> {
        let value = i64::try_from(index).ok().and_then(|i| i.checked_mul(i64::from(self.config.frame_duration))).ok_or("frame index out of range")?;
        let (pts, duration) = (cm_time(value, self.config.timescale), cm_time(i64::from(self.config.frame_duration), self.config.timescale));
        // SAFETY: the session and buffer are valid (VideoToolbox retains the buffer as long as it
        // needs it); no frame properties, refcon or info-flags out-pointer.
        let status = unsafe { self.session.session.encode_frame(buffer, pts, duration, None, std::ptr::null_mut(), std::ptr::null_mut()) };
        if status != 0 {
            return Err(format!("VTCompressionSessionEncodeFrame failed ({status})"));
        }
        self.session_frames += 1;
        if self.session_frames == 1 {
            // the first compressed frame carries the parameter sets the container needs
            // SAFETY: the session is valid.
            require(unsafe { self.session.session.complete_frames(pts) }, "to finish the first frame")?;
        }
        Ok(())
    }

    /// Finish every pending frame and return them.
    fn flush(&mut self) -> Result<Vec<VtPacket>, String> {
        // SAFETY: the session is valid; an invalid time means "all pending frames".
        let finished = require(unsafe { self.session.session.complete_frames(invalid_time()) }, "to finish the pending frames");
        self.collect(finished, self.submitted)
    }

    /// What came out after a call that ended as `called` says, restarting the session if it failed at or before
    /// picture `at`.
    fn collect(&mut self, called: Result<(), String>, at: u64) -> Result<Vec<VtPacket>, String> {
        let (mut packets, failed) = self.drain();
        self.answer(&packets);
        if let Some(why) = called.err().or(failed) {
            packets.extend(self.recover(why, at)?);
        }
        Ok(packets)
    }

    /// Forget the pictures `packets` answer.
    fn answer(&mut self, packets: &[VtPacket]) {
        let duration = i64::from(self.config.frame_duration);
        for p in packets {
            self.delivered = true;
            while self.unanswered.front().is_some_and(|(i, _)| i64::try_from(*i).is_ok_and(|i| i.saturating_mul(duration) <= p.pts)) {
                self.unanswered.pop_front();
            }
        }
    }

    /// The session failed for `why`: go on with a new one, or say that the encoder stopped. A session that never
    /// gave a frame is not restarted, so that the caller can try another way in (RGBA pictures refused).
    fn recover(&mut self, why: String, at: u64) -> Result<Vec<VtPacket>, String> {
        if !self.delivered {
            return Err(why);
        }
        let at = self.unanswered.front().map_or(at, |(i, _)| *i);
        let apart = RESTART_SECONDS * u64::from(self.config.timescale) / u64::from(self.config.frame_duration.max(1));
        let restartable = !self.unanswered.is_empty() && self.restarted_at.is_none_or(|last| at.saturating_sub(last) >= apart);
        let restarted = if restartable { self.restart() } else { Err("it cannot be started again here".into()) };
        match restarted {
            Ok(packets) => {
                log::warn!("VideoToolbox failed ({why}): a new session goes on from picture {at}");
                self.restarted_at = Some(at);
                self.restarts.push(at);
                Ok(packets)
            }
            Err(again) => {
                self.stopped_at = Some(at);
                Err(format!("{why}; {again}"))
            }
        }
    }

    /// A new session with the same settings, given every unanswered picture again. Its first frame is a key frame,
    /// and the stream can go on only if its parameter sets are those the file was started with.
    fn restart(&mut self) -> Result<Vec<VtPacket>, String> {
        // another session of this process found the encoder silent: nothing new is opened on it
        if watched::HARDWARE.hung() {
            return Err(filmcraft_export::HARDWARE_SILENT.into());
        }
        let before = self.parameter_sets();
        let (new, ..) = Self::open(self.config.clone(), self.input)?;
        (self.session, self.pool, self.session_frames) = (new.session, new.pool, 0);
        let pending: Vec<_> = self.unanswered.iter().cloned().collect();
        for (index, buffer) in &pending {
            self.submit(*index, buffer)?;
        }
        // SAFETY: the session is valid; an invalid time means "all pending frames".
        require(unsafe { self.session.session.complete_frames(invalid_time()) }, "to finish the pictures given again")?;
        let (packets, failed) = self.drain();
        if let Some(why) = failed {
            return Err(why);
        }
        if self.parameter_sets() != before {
            return Err("the new session writes other parameter sets".into());
        }
        self.answer(&packets);
        Ok(packets)
    }

    /// The compressed frames that came out, up to the first failure, and what it was. What came after a failed
    /// frame is dropped: it may refer to it.
    fn drain(&mut self) -> (Vec<VtPacket>, Option<String>) {
        let outputs = std::mem::take(&mut *self.session.shared.out.lock().unwrap_or_else(PoisonError::into_inner));
        let mut packets = Vec::with_capacity(outputs.len());
        for o in outputs {
            match o {
                Output::Packet(p) => {
                    #[cfg(test)]
                    if self.faults.first().is_some_and(|at| p.pts >= (*at as i64).saturating_mul(i64::from(self.config.frame_duration))) {
                        self.faults.remove(0);
                        return (packets, Some("a made-up failure".into()));
                    }
                    packets.push(p);
                }
                Output::Failed(why) => return (packets, Some(why)),
            }
        }
        (packets, None)
    }

    fn parameter_sets(&self) -> Option<ParamSets> {
        self.session.shared.params.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

use watched::{Silent, Watched};

#[cfg(test)]
mod hang_tests;
mod marker;
#[cfg(test)]
mod property_tests;
#[cfg(test)]
mod restart_tests;
#[cfg(test)]
mod tests;
mod watched;
#[cfg(test)]
mod watched_tests;

#[cfg(test)]
mod apple_nv12_transfer {
    //! Test-only bridge to Apple's independent pixel-transfer operation.

    use std::ptr::NonNull;

    use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
    use objc2_core_video::{
        CVAttachmentMode, CVImageBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
        CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
        kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferColorPrimariesKey, kCVImageBufferTransferFunction_ITU_R_709_2,
        kCVImageBufferTransferFunctionKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferIOSurfacePropertiesKey,
    };
    use objc2_video_toolbox::{VTPixelTransferSession, VTSessionSetProperty, kVTPixelTransferPropertyKey_DestinationYCbCrMatrix};

    use super::tests::fixture::{H, W};

    pub(super) struct Transfer {
        session: CFRetained<VTPixelTransferSession>,
        source: CFRetained<CVImageBuffer>,
        dest: CFRetained<CVImageBuffer>,
    }

    fn buffer(format: [u8; 4]) -> CFRetained<CVImageBuffer> {
        let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        // SAFETY: immutable CoreVideo attribute key.
        let attrs = CFDictionary::<CFString, CFType>::from_slices(&[unsafe { kCVPixelBufferIOSurfacePropertiesKey }], &[io.as_ref()]);
        let mut raw = std::ptr::null_mut();
        // SAFETY: attributes have the documented CF types and raw is a valid out pointer.
        let status = unsafe { CVPixelBufferCreate(None, W as usize, H as usize, u32::from_be_bytes(format), Some(attrs.as_ref()), NonNull::from(&mut raw)) };
        assert_eq!(status, 0, "create transfer buffer");
        // SAFETY: successful Create returns a retained reference.
        unsafe { CFRetained::from_raw(NonNull::new(raw).expect("transfer buffer")) }
    }

    struct Lock<'a>(&'a CVImageBuffer, CVPixelBufferLockFlags);

    impl<'a> Lock<'a> {
        fn new(buffer: &'a CVImageBuffer, flags: CVPixelBufferLockFlags) -> Self {
            // SAFETY: buffer stays retained throughout the lock.
            assert_eq!(unsafe { CVPixelBufferLockBaseAddress(buffer, flags) }, 0, "lock transfer buffer");
            Self(buffer, flags)
        }
    }

    impl Drop for Lock<'_> {
        fn drop(&mut self) {
            // SAFETY: new locked this live buffer with the same flags.
            unsafe { CVPixelBufferUnlockBaseAddress(self.0, self.1) };
        }
    }

    impl Transfer {
        pub(super) fn new() -> Self {
            let mut raw = std::ptr::null_mut();
            // SAFETY: raw is a valid out pointer; None selects the default allocator.
            let status = unsafe { VTPixelTransferSession::create(None, NonNull::from(&mut raw)) };
            assert_eq!(status, 0, "create pixel transfer");
            // SAFETY: successful Create returns a retained session.
            let session = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("transfer session")) };
            let source = buffer(*b"BGRA");
            let dest = buffer(*b"420v");
            // SAFETY: all keys/values are immutable framework constants. Both objects are retained,
            // and the transfer session is toll-free usable as a VTSessionRef for its properties.
            let status = unsafe {
                source.set_attachment(kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref(), CVAttachmentMode::ShouldPropagate);
                source.set_attachment(
                    kCVImageBufferTransferFunctionKey,
                    kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(),
                    CVAttachmentMode::ShouldPropagate,
                );
                VTSessionSetProperty(session.as_ref(), kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref()))
            };
            assert_eq!(status, 0, "set transfer matrix");
            Self { session, source, dest }
        }

        pub(super) fn convert(&mut self, rgba: &[u8]) -> [Vec<u8>; 3] {
            let (w, h) = (W as usize, H as usize);
            assert_eq!(rgba.len(), w * h * 4);
            {
                let _lock = Lock::new(&self.source, CVPixelBufferLockFlags(0));
                let base = CVPixelBufferGetBaseAddress(&self.source).cast::<u8>();
                let stride = CVPixelBufferGetBytesPerRow(&self.source);
                assert!(!base.is_null() && stride >= w * 4);
                // SAFETY: locked packed BGRA, created here at W × H; stride includes padding.
                let dst = unsafe { std::slice::from_raw_parts_mut(base, stride * h) };
                for (input, output) in rgba.chunks_exact(w * 4).zip(dst.chunks_exact_mut(stride)) {
                    for (src, dst) in input.as_chunks::<4>().0.iter().zip(output[..w * 4].as_chunks_mut::<4>().0) {
                        dst.copy_from_slice(&[src[2], src[1], src[0], src[3]]);
                    }
                }
            }
            // SAFETY: valid unlocked source and destination buffers retained by self.
            assert_eq!(unsafe { self.session.transfer_image(&self.source, &self.dest) }, 0, "convert BGRA to 420v");
            let _lock = Lock::new(&self.dest, CVPixelBufferLockFlags::ReadOnly);
            let mut packed = [Vec::new(), Vec::new(), Vec::new()];
            for (plane, rows) in [(0, h), (1, h / 2)] {
                let base = CVPixelBufferGetBaseAddressOfPlane(&self.dest, plane).cast::<u8>();
                let stride = CVPixelBufferGetBytesPerRowOfPlane(&self.dest, plane);
                assert!(!base.is_null() && stride >= w);
                // SAFETY: locked video-range NV12 created at W × H; luma has H rows and the
                // interleaved chroma plane H/2, each stride returned by CoreVideo.
                let src = unsafe { std::slice::from_raw_parts(base, stride * rows) };
                for row in src.chunks_exact(stride) {
                    if plane == 0 {
                        packed[0].extend_from_slice(&row[..w]);
                    } else {
                        for pair in row[..w].as_chunks::<2>().0 {
                            packed[1].push(pair[0]);
                            packed[2].push(pair[1]);
                        }
                    }
                }
            }
            packed
        }
    }
}
