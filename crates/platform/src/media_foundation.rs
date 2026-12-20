//! Media Foundation / Direct3D 11 (Windows) hardware H.264 / HEVC / VP8 / VP9 / AV1 decoding.
//!
//! The decoder is a Direct3D-aware decoder MFT (Microsoft's H.264 decoder, the HEVC Video
//! Extensions' decoder, or a vendor's synchronous hardware MFT) driven at the level of single
//! access units: the container demuxer FilmCraft already has supplies the samples, so there is no
//! Source Reader and no second media pipeline. The MFT is given the process's Direct3D 11 video
//! device through an `IMFDXGIDeviceManager`, which makes it decode with DXVA on the GPU's video
//! engine and return NV12 (8-bit) / P010 (10-bit) surfaces as Direct3D 11 textures.
//!
//! ```text
//! avcC / hvcC sample ──► Annex B ──► decoder MFT ──DXVA──► NV12 / P010 texture
//!                                                              │ copy to a staging texture (GPU → CPU)
//!                                                              ▼
//!                                          planar Yuv8 / Yuv16 VideoFrame ──► HybridDecoder
//! ```
//!
//! "Hardware" is verified, not assumed: a decoder MFT that is not Direct3D-aware, or that hands
//! back system-memory samples (Microsoft's decoders do that when DXVA is unavailable), is
//! declined or fails the stream, so [`crate::HybridDecoder`] continues with FilmCraft's own
//! decoder and Windows' software decoding is never used in its place. Streams the GPU's DXVA
//! decoder does not list (profile, bit depth, chroma format, size) are declined up front.
//!
//! CPU consumers use `gpu::Readback`. Supported resident 8-bit previews instead
//! copy to a private NV12 texture and import it into the monitor's GPU device.
//!
//! The modules that call into Windows (`gpu`, `mft`) are the FFI modules of this backend
//! (docs/adr/0001-platform-ffi.md); this one is safe code.

#[allow(unsafe_code)]
pub(crate) mod gpu;
pub(crate) use gpu::selected_vendor;
pub use gpu::{clear_video_adapter, select_video_adapter};
pub(crate) fn encoder_device() -> std::result::Result<windows::Win32::Graphics::Direct3D11::ID3D11Device, String> {
    gpu::encoder_device(mft::api()?)
}
#[allow(unsafe_code)]
pub(crate) mod mft;
mod stream;

use std::sync::Arc;
use std::time::{Duration, Instant};

use filmcraft_codecs::hw::{FrameCodec, NalCodec, StreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};

use self::gpu::{Gpu, Readback, SurfaceFormat};
pub use self::gpu::{install_dx12, install_vulkan, open_vulkan};
use self::mft::{MfApi, Mft, Poll};
use self::stream::Stream;
use crate::biplanar::{self, Geometry};

/// Request Win32 external memory only for bridges on this adapter.
pub fn vulkan_video_enabled(adapter: &wgpu::Adapter) -> bool {
    use filmcraft_gpu::adapter::video_interop_enabled;
    let info = adapter.get_info();
    info.backend == wgpu::Backend::Vulkan
        && (video_interop_enabled("FILMCRAFT_MF_VULKAN")
            || (video_interop_enabled("FILMCRAFT_GPU_NV12")
                && match info.vendor {
                    0x10de => video_interop_enabled("FILMCRAFT_NVENC_VULKAN"),
                    0x1002 => video_interop_enabled("FILMCRAFT_AMF_VULKAN"),
                    _ => false,
                }))
}

/// Match the decoder and encoder to the selected Vulkan physical device.
/// A failed match leaves the caller's ordinary device creation path available.
pub fn open_video_device(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)> {
    if !vulkan_video_enabled(adapter) {
        return None;
    }
    let open = || {
        let luid = crate::amf::vulkan_luid(adapter).ok_or("no Vulkan adapter LUID")?;
        let pair = open_vulkan(adapter, desc)?;
        select_video_adapter(luid)?;
        Ok::<_, String>(pair)
    };
    open().map_err(|why| log::warn!("Vulkan video sharing unavailable: {why}")).ok()
}

/// Pictures the decoder may hold back (a DPB is at most 16 frames; more means it lost track).
const MAX_IN_FLIGHT: usize = 64;
/// Upper bound on the outputs taken per call: a misbehaving MFT cannot make a decode call loop.
const MAX_OUTPUTS_PER_CALL: usize = 4096;

/// Whether submitting `sample` will produce a picture: VP8's show_frame bit is bit 4 of the frame
/// tag, and a hidden frame (alt-ref) updates the references but is never output. Every other codec
/// outputs one picture per submitted access unit.
fn expects_picture(stream: &Stream, sample: &[u8]) -> bool {
    !matches!(stream, Stream::Frame(info) if info.codec == FrameCodec::Vp8) || sample.first().is_none_or(|tag| tag & 0x10 != 0)
}

/// The presentation times of submitted access units whose picture has not come out yet.
#[derive(Default)]
struct InFlight(Vec<i64>);

impl InFlight {
    /// Account for an access unit the decoder accepted. Hidden pictures are not awaited, so a run
    /// of them cannot hit the bound; a decoder that really keeps pictures back still does.
    fn submitted(&mut self, pts: i64, expects_picture: bool) -> std::result::Result<(), String> {
        if expects_picture {
            self.0.push(pts);
        }
        // a decoder holds back a DPB's worth of pictures at most
        if self.0.len() > MAX_IN_FLIGHT {
            return Err(format!("the decoder holds {} pictures back", self.0.len()));
        }
        Ok(())
    }

    /// The submitted presentation time an output stamped `t` belongs to.
    fn take(&mut self, t: i64) -> i64 {
        if let Some(i) = self.0.iter().position(|&p| p == t) {
            return self.0.swap_remove(i);
        }
        // the MFT restamped it: pictures come out in presentation order, so the earliest
        match self.0.iter().enumerate().min_by_key(|(_, p)| **p).map(|(i, _)| i) {
            Some(i) => self.0.swap_remove(i),
            None => t,
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// The stream description of a sample entry this backend could take (`avcC` / `hvcC` / `vpcC` /
/// `av1C`, or a `vp08` entry), or `None` for other codecs and unreadable configuration records.
pub fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
    use filmcraft_codecs::hw::{FrameStreamInfo, NalStreamInfo};
    match NalStreamInfo::from_entry(entry) {
        Some(r) => r.ok().map(StreamInfo::Nal),
        None => FrameStreamInfo::from_entry(entry)?.ok().map(StreamInfo::Frame),
    }
}

/// Whether Media Foundation and a Direct3D 11 video device exist on this system.
pub fn available() -> bool {
    mft::api().and_then(Gpu::shared).is_ok()
}

/// What each codec's decoders and the GPU's DXVA profiles offer on this machine (diagnostics:
/// `examples/mfcaps.rs`).
pub fn capabilities() -> String {
    use windows::Win32::Graphics::Direct3D11 as d3d;
    use windows::Win32::Media::MediaFoundation as mf;
    let (api, gpu) = match mft::api().and_then(|a| Gpu::shared(a).map(|g| (a, g))) {
        Ok(x) => x,
        Err(e) => return format!("no Media Foundation / Direct3D 11 video device: {e}"),
    };
    let mut out = format!("adapter: {}\n", gpu.name());
    for (name, subtype) in [
        ("H.264", mf::MFVideoFormat_H264),
        ("HEVC", mf::MFVideoFormat_HEVC),
        ("VP8", mf::MFVideoFormat_VP80),
        ("VP9", mf::MFVideoFormat_VP90),
        ("AV1", mf::MFVideoFormat_AV1),
    ] {
        let list = mft::describe(api, subtype);
        out += &format!("{name} decoder MFTs: {}\n", if list.is_empty() { "none".into() } else { list.join("; ") });
    }
    let profiles = gpu.profiles();
    for (name, guid) in [
        ("H.264 VLD", d3d::D3D11_DECODER_PROFILE_H264_VLD_NOFGT),
        ("HEVC Main", d3d::D3D11_DECODER_PROFILE_HEVC_VLD_MAIN),
        ("HEVC Main 10", d3d::D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10),
        ("VP8", d3d::D3D11_DECODER_PROFILE_VP8_VLD),
        ("VP9 profile 0", d3d::D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0),
        ("VP9 profile 2 (10-bit)", d3d::D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2),
        ("AV1 profile 0", d3d::D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0),
        ("AV1 profile 1", d3d::D3D11_DECODER_PROFILE_AV1_VLD_PROFILE1),
        ("AV1 profile 2", d3d::D3D11_DECODER_PROFILE_AV1_VLD_PROFILE2),
    ] {
        out += &format!("DXVA {name}: {}\n", profiles.contains(&guid));
    }
    out
}

/// Where a decoder's time went (wall clock), for diagnostics (`examples/mfprobe.rs --time`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Timings {
    /// Pictures returned.
    pub frames: u64,
    /// Feeding the MFT and waiting for its pictures (the DXVA decode itself).
    pub decode: Duration,
    /// GPU to CPU: copy of the picture to the staging texture and its mapping.
    pub readback: Duration,
    /// CPU: staging memory to planar `Yuv8` / `Yuv16`.
    pub convert: Duration,
}

/// The Media Foundation decoder for one `avcC` / `hvcC` stream.
pub struct MfDecoder {
    stream: Stream,
    /// The stream as the hybrid decoder's tests (random access, disposable) see it.
    info: StreamInfo,
    format: SurfaceFormat,
    geometry: Geometry,
    api: &'static MfApi,
    gpu: Arc<Gpu>,
    /// `None` only after a failed reset: made again on the next sample.
    mft: Option<Mft>,
    readback: Readback,
    deferred: Option<gpu::DeferredCache>,
    /// Submitted access units whose picture has not come out yet.
    in_flight: InFlight,
    /// The next sample must carry the parameter sets (first of a run, after a reset or flush).
    need_headers: bool,
    /// The run started at a CRA / BLA picture: its RASL pictures are not decodable and are left
    /// out (as the software decoder does).
    skip_rasl: bool,
    first: bool,
    /// The size the MFT declares for its pictures was checked against the stream's (VP8: the
    /// sample entry's; VP9: the key frame's; AV1: the sequence header's). A decoder that
    /// disagrees would show padding or crop.
    size_checked: bool,
    /// [`VideoDecoder::flush`] drained the MFT, which then behaves as at the end of a stream: it
    /// only restarts at an IDR picture, the references of the run are gone.
    drained: bool,
    /// Test hook: fail every decode once this many samples were fed.
    fail_after: Option<u64>,
    fed: u64,
    name: &'static str,
    timings: Timings,
}

impl MfDecoder {
    /// A decoder for the stream, or why Media Foundation does not take it (unsupported format, no
    /// DXVA decoder for it on the GPU, no Direct3D-aware decoder MFT).
    pub fn new(stream: impl Into<Stream>) -> std::result::Result<Self, String> {
        let stream = stream.into();
        let plan = stream.plan()?;
        let start = Instant::now();
        let api = mft::api()?;
        let gpu = Gpu::shared(api)?;
        gpu.supports(plan.profile, plan.format, plan.size)?;
        let format = plan.format;
        let device_time = start.elapsed();
        let transform = Instant::now();
        let mft = Mft::new(api, &gpu, &stream.spec(format))?;
        crate::transfers::decoder_opened(device_time, transform.elapsed());
        log::info!("hardware decoding: {} on {}", mft.name(), gpu.name());
        let geometry = stream.first_geometry(format);
        Ok(Self {
            name: stream.name(),
            info: stream.info(),
            geometry,
            stream,
            format,
            api,
            gpu,
            mft: Some(mft),
            readback: Readback::default(),
            deferred: None,
            in_flight: InFlight::default(),
            need_headers: true,
            skip_rasl: false,
            first: true,
            size_checked: false,
            drained: false,
            fail_after: None,
            fed: 0,
            timings: Timings::default(),
        })
    }

    /// Keep a private GPU copy of NV12 pictures until CPU pixels are requested.
    /// Useful for sparse timeline seeks. Readback stays eager on allocation failure.
    pub fn defer_nv12_readback(&mut self) {
        self.deferred = Some(gpu::DeferredCache::default());
    }

    /// Test hook: from the `n`-th sample on, every decode fails as a lost device would.
    pub fn fail_after(&mut self, n: u64) {
        self.fail_after = Some(n);
    }

    /// Where the time went so far.
    pub fn timings(&self) -> Timings {
        self.timings
    }

    /// Name of the decoder MFT in use (diagnostics and tests).
    pub fn mft_name(&self) -> &str {
        self.mft.as_ref().map_or("", Mft::name)
    }

    /// A VP8 / VP9 / AV1 decoder must output the stream's picture size: the sample entry's for VP8,
    /// the one the bitstream declares for VP9 / AV1 (H.264 / HEVC decoders report coded or cropped
    /// sizes, which the cropping handles).
    fn check_size(&mut self) -> std::result::Result<(), String> {
        self.size_checked = true;
        let (_, _, w, h) = self.geometry.crop;
        match (&self.stream, self.mft.as_ref().and_then(Mft::output_size)) {
            (Stream::Frame(_), Some(got)) if got != (w, h) => Err(format!("the decoder outputs {}x{} pictures, the stream says {w}x{h}", got.0, got.1)),
            _ => Ok(()),
        }
    }

    /// Take every picture the decoder has ready (presentation order).
    fn collect(&mut self, out: &mut Vec<DecodedFrame>) -> std::result::Result<(), String> {
        for _ in 0..MAX_OUTPUTS_PER_CALL {
            let Some(mft) = self.mft.as_ref() else { return Ok(()) };
            match mft.poll()? {
                Poll::NeedInput => return Ok(()),
                Poll::FormatChanged => self.size_checked = false,
                Poll::Frame(sample, t) => {
                    if !self.size_checked {
                        self.check_size()?;
                    }
                    let geometry = self.geometry;
                    if let Some(frame) = self
                        .deferred
                        .as_ref()
                        .and_then(|cache| cache.retain(&self.gpu, &sample, self.format, geometry))
                        .or_else(|| gpu::try_resident(&self.gpu, &sample, self.format, geometry))
                    {
                        self.timings.frames += 1;
                        let pts = self.in_flight.take(t);
                        out.push(DecodedFrame { pts, frame, draft: false });
                        continue;
                    }
                    let (t0, mut convert) = (Instant::now(), Duration::ZERO);
                    let frame = self.readback.read(&self.gpu, &sample, self.format, |b| {
                        let c0 = Instant::now();
                        let f = biplanar::to_frame(b, &geometry);
                        convert = c0.elapsed();
                        f
                    })?;
                    self.timings.frames += 1;
                    self.timings.convert += convert;
                    self.timings.readback += t0.elapsed().saturating_sub(convert);
                    let pts = self.in_flight.take(t);
                    out.push(DecodedFrame { pts, frame, draft: false });
                }
            }
        }
        Err("the decoder keeps producing output".into())
    }

    fn feed(&mut self, annex_b: &[u8], pts: i64, expects_picture: bool) -> std::result::Result<Vec<DecodedFrame>, String> {
        let mut out = Vec::new();
        for attempt in 0..2 {
            let Some(mft) = self.mft.as_ref() else { return Err("no decoder".into()) };
            if mft.input(self.api, annex_b, pts)? {
                self.in_flight.submitted(pts, expects_picture)?;
                self.need_headers = false;
                self.collect(&mut out)?;
                return Ok(out);
            }
            // full: take what it has ready, then offer the sample again
            self.collect(&mut out)?;
            if attempt == 1 {
                break;
            }
        }
        Err("the decoder does not accept input".into())
    }
}

impl VideoDecoder for MfDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        self.fed += 1;
        if self.fail_after.is_some_and(|n| self.fed > n) {
            return Err(CodecError::Decode("Media Foundation decoder failed (test hook)".into()));
        }
        gpu::ensure_com().map_err(CodecError::Decode)?;
        if self.drained {
            // A drained MFT cannot go on from the middle of a GOP (software decoders can). The
            // GOP cache seeks (`reset`) after every flush, so this is an error only for callers
            // that continue after one: the hybrid decoder then replays the run in software.
            if !self.stream.is_restart(sample) {
                return Err(CodecError::Decode("the hardware decoder was drained and restarts only at an IDR picture".into()));
            }
            self.drained = false;
            self.first = true;
        }
        if let Stream::Nal(info) = &self.stream
            && info.codec == NalCodec::Hevc
        {
            let types = info.nal_types(sample);
            if types.iter().any(|t| (16..=23).contains(t)) {
                // CRA / BLA starting a run: its RASL pictures reference pictures we never decoded.
                self.skip_rasl = self.first && types.iter().any(|t| (16..=21).contains(t) && !(19..=20).contains(t));
            } else if self.skip_rasl && types.iter().any(|t| matches!(t, 8 | 9)) {
                self.first = false;
                return Ok(Vec::new());
            }
        }
        self.first = false;
        // a VP9 key frame says the picture's size and colour (they are not in the container)
        if let Some(g) = self.stream.declared_picture(sample) {
            self.geometry = g;
        }
        let annex_b = self.stream.input(sample, self.need_headers).map_err(CodecError::Decode)?;
        if self.mft.is_none() {
            let mft = Mft::new(self.api, &self.gpu, &self.stream.spec(self.format)).map_err(CodecError::Decode)?;
            self.mft = Some(mft);
            self.size_checked = false;
            self.need_headers = true;
        }
        let (t0, spent) = (Instant::now(), self.timings.readback + self.timings.convert);
        let expects_picture = expects_picture(&self.stream, sample);
        let r = self.feed(&annex_b, pts, expects_picture).map_err(|e| {
            self.gpu.note_failure();
            CodecError::Decode(e)
        });
        let copying = (self.timings.readback + self.timings.convert).saturating_sub(spent);
        self.timings.decode += t0.elapsed().saturating_sub(copying);
        r
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        let mut out = Vec::new();
        if gpu::ensure_com().is_err() {
            return out;
        }
        let drained = self.mft.as_ref().map(Mft::drain).transpose().and_then(|_| self.collect(&mut out));
        if let Err(e) = drained {
            log::warn!("{}: {e} while flushing", self.name);
        }
        self.in_flight.clear();
        // what follows a drain starts like a new run: the decoder is given the headers again
        self.need_headers = true;
        self.drained = true;
        out
    }

    fn reset(&mut self) {
        // after a seek no reference picture survives
        if gpu::ensure_com().is_ok() && self.mft.as_ref().map(Mft::flush).transpose().is_err() {
            self.mft = None;
        }
        self.in_flight.clear();
        self.need_headers = true;
        self.skip_rasl = false;
        self.first = true;
        self.size_checked = false;
        self.drained = false;
    }

    fn name(&self) -> &str {
        self.name
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.info.is_disposable(sample)
    }
}

impl Drop for MfDecoder {
    fn drop(&mut self) {
        // the decoder MFT is released on whichever thread drops the decoder: it needs COM
        let _ = gpu::ensure_com();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_codecs::hw::FrameStreamInfo;
    use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry, VideoParams};

    fn frame(codec: FrameCodec) -> Stream {
        Stream::Frame(FrameStreamInfo::for_tests(codec, 0, 8, (1, 1), (640, 360)))
    }

    /// VP8's frame tag: bit 4 is show_frame. A hidden (alt-ref) frame updates references but no
    /// picture comes out, so it must not be awaited: a long run of them would otherwise hit
    /// MAX_IN_FLIGHT and fail the stream.
    #[test]
    fn hidden_vp8_frames_are_not_awaited() {
        let vp8 = frame(FrameCodec::Vp8);
        let hidden = [0x00];
        let shown = [0x10];
        assert!(!expects_picture(&vp8, &hidden));
        assert!(expects_picture(&vp8, &shown));
        // only VP8 has hidden frames: every sample of the other codecs is a picture
        assert!(expects_picture(&frame(FrameCodec::Vp9), &hidden));
        assert!(expects_picture(&frame(FrameCodec::Av1), &hidden));

        let mut in_flight = InFlight::default();
        for pts in 0..(MAX_IN_FLIGHT as i64 * 4) {
            in_flight.submitted(pts, expects_picture(&vp8, &hidden)).unwrap();
        }
        assert!(in_flight.0.is_empty(), "hidden frames were awaited");
        // shown frames are awaited, and the bound still catches a decoder that keeps them
        for pts in 0..MAX_IN_FLIGHT as i64 {
            in_flight.submitted(pts, expects_picture(&vp8, &shown)).unwrap();
        }
        assert!(in_flight.submitted(MAX_IN_FLIGHT as i64, true).is_err());
    }

    fn vp8_entry() -> SampleEntry {
        SampleEntry {
            format: FourCc(*b"vp08"),
            data_reference_index: 1,
            codec: CodecConfig::Unknown { fourcc: FourCc(*b"vp08"), raw: Vec::new() },
            video: Some(VideoParams { width: 320, height: 240, ..VideoParams::default() }),
            audio: None,
            bitrate: None,
        }
    }

    /// (The name is from when Media Foundation declined VP8.) A `vp08` entry is now taken: it
    /// gets a VP8 stream description like the one the other backends use.
    #[test]
    fn vp8_is_not_offered_to_the_windows_decoder() {
        let info = FrameStreamInfo::from_entry(&vp8_entry()).unwrap().unwrap();
        assert_eq!(info.codec, FrameCodec::Vp8);
        assert!(matches!(stream_info(&vp8_entry()), Some(StreamInfo::Frame(f)) if f.codec == FrameCodec::Vp8));
    }
}
