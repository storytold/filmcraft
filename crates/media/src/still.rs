//! Still images (PNG, JPEG, GIF, WebP, native AVIF, TIFF, BMP, Targa, DPX, OpenEXR, Radiance HDR, DNG camera raw, PSD, PhotoCraft) as media
//! sources. Animated PNG and GIF files open as movies instead ([`crate::animated`]); here they would
//! show their first frame.
//!
//! JPEG, PNG, WebP and TIFF stills (including the uncompressed / PackBits YCbCr TIFFs read by our
//! own decoder) are turned upright by their EXIF Orientation (a phone photo stored sideways
//! decodes with its size swapped), so everything downstream sees the picture as the camera meant
//! it. DNG and the other formats ignore it.

use std::sync::Arc;

use filmcraft_frame::{PixelData, VideoFrame};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use image::ImageDecoder;
use image::metadata::Orientation;

use crate::{FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, Result, VideoStreamInfo};

pub mod avif;
pub mod dng;
pub mod exr;
pub mod hdr;
mod pcraft;
pub mod psd;
mod ycbcr_tiff;

/// Default still duration (Premiere's preference default is 5 seconds).
pub const DEFAULT_STILL_DURATION: Tick = Tick(5 * TICKS_PER_SECOND);

/// Whether `b` (the contents of the file `name`) is a still image we decode.
pub fn sniff(name: &str, b: &[u8]) -> bool {
    crate::dpx::sniff(b)
        || hdr::sniff(b)
        || pcraft::sniff(name, b)
        || psd::sniff(b)
        || avif::sniff(b)
        || crate::tga::sniff(name, b)
        || b.starts_with(b"\x89PNG")
        || b.starts_with(&[0xFF, 0xD8, 0xFF])
        || b.starts_with(b"GIF8")
        || (b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP")
        || b.starts_with(b"II*\0")
        || b.starts_with(b"MM\0*")
        || b.starts_with(b"BM")
}

/// A decoded picture: straight-alpha RGBA8, top row first.
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Whether any pixel is not fully opaque.
    pub has_alpha: bool,
    /// The EXIF Orientation the decoder applied to turn the stored picture upright
    /// (`NoTransforms` when the format ignores it or none was present): the mapping
    /// from stored pixel coordinates to these pixels.
    pub orientation: Orientation,
}

/// Decode a still image file. Targa and PhotoCraft bundles also use the file name.
pub fn decode_raster(name: &str, bytes: &[u8]) -> Result<Raster> {
    if avif::sniff(bytes) {
        return avif::decode(name, bytes);
    }
    if crate::dpx::sniff(bytes) {
        return crate::dpx::decode(name, bytes);
    }
    if crate::tga::sniff(name, bytes) {
        return crate::tga::decode(name, bytes);
    }
    if psd::sniff(bytes) {
        return psd::decode(name, bytes);
    }
    if ycbcr_tiff::sniff(bytes) {
        return ycbcr_tiff::decode(name, bytes);
    }
    if pcraft::sniff(name, bytes) {
        return pcraft::decode(name, bytes);
    }
    let (img, orientation) = load_upright(name, bytes)?;
    let has_alpha = img.color().has_alpha();
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Raster { width, height, rgba: rgba.into_raw(), has_alpha, orientation })
}

/// A picture the image crate decodes (PNG, JPEG, WebP, TIFF, GIF, BMP), at the file's own depth and
/// turned upright, with the orientation that did it.
fn load_upright(name: &str, bytes: &[u8]) -> Result<(image::DynamicImage, Orientation)> {
    check_pixel_count(name, bytes)?;
    let orientation = exif_orientation(bytes);
    let mut img = image::load_from_memory(bytes).map_err(|e| MediaError::Decode(format!("{name}: {e}")))?;
    img.apply_orientation(orientation);
    Ok((img, orientation))
}

/// A decoded still or image-sequence frame at the depth its file stores: 16 bits per channel when it
/// holds more than 8, else 8.
pub(crate) struct StillFrame {
    pub frame: VideoFrame,
    pub has_alpha: bool,
    pub orientation: Orientation,
}

impl StillFrame {
    /// For the media info, e.g. "RGBA 16-bit".
    pub fn pixel_format(&self) -> String {
        let bits = if matches!(self.frame.data, PixelData::Rgba16(_)) { 16 } else { 8 };
        format!("{} {bits}-bit", if self.has_alpha { "RGBA" } else { "RGB" })
    }

    /// At 8 bits per channel; an 8-bit frame hands over its buffer.
    pub fn into_raster(self) -> Raster {
        let (width, height) = (self.frame.width, self.frame.height);
        let rgba = match self.frame.data {
            PixelData::Rgba8(px) => Arc::unwrap_or_clone(px),
            _ => self.frame.to_rgba8(),
        };
        Raster { width, height, rgba, has_alpha: self.has_alpha, orientation: self.orientation }
    }
}

impl From<Raster> for StillFrame {
    fn from(r: Raster) -> Self {
        Self { frame: VideoFrame::rgba8(r.width, r.height, r.rgba), has_alpha: r.has_alpha, orientation: r.orientation }
    }
}

/// [`decode_raster`] without narrowing: PNG, TIFF, DPX and PSD pictures of more than 8 bits per
/// channel keep them. One too large to hold at 16 bits in the memory [`MAX_PIXELS`] allows is
/// decoded at 8.
pub(crate) fn decode_frame(name: &str, bytes: &[u8]) -> Result<StillFrame> {
    if crate::dpx::sniff(bytes) {
        return crate::dpx::decode_frame(name, bytes, fits_16_bits);
    }
    if psd::sniff(bytes) {
        return psd::decode_frame(name, bytes, fits_16_bits);
    }
    if avif::sniff(bytes) || crate::tga::sniff(name, bytes) || ycbcr_tiff::sniff(bytes) || pcraft::sniff(name, bytes) {
        return Ok(decode_raster(name, bytes)?.into());
    }
    let (img, orientation) = load_upright(name, bytes)?;
    let color = img.color();
    let (width, height) = (img.width(), img.height());
    let frame = if color.bytes_per_pixel() > color.channel_count() && fits_16_bits(width, height) {
        VideoFrame::rgba16(width, height, img.into_rgba16().into_raw())
    } else {
        VideoFrame::rgba8(width, height, img.into_rgba8().into_raw())
    };
    Ok(StillFrame { frame, has_alpha: color.has_alpha(), orientation })
}

/// Most pixels a decoded still may have: 1 GiB of RGBA, as the other raster decoders allow. The
/// image crate's own allocation limit covers the native decode only, not the RGBA copy made after it.
const MAX_PIXELS: u64 = 1 << 28;

/// Whether a `w`×`h` picture keeps 16 bits per channel: half of [`MAX_PIXELS`], the same memory.
fn fits_16_bits(w: u32, h: u32) -> bool {
    u64::from(w) * u64::from(h) <= MAX_PIXELS / 2
}

/// Refuse a picture whose header (read without decoding pixels) declares more than [`MAX_PIXELS`].
fn check_pixel_count(name: &str, bytes: &[u8]) -> Result<()> {
    let dims = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok().and_then(|r| r.into_decoder().ok()).map(|d| d.dimensions());
    match dims {
        Some((w, h)) if u64::from(w) * u64::from(h) > MAX_PIXELS => Err(MediaError::Unsupported(format!("{name}: picture of {w} x {h} pixels is too large"))),
        _ => Ok(()),
    }
}

/// The EXIF Orientation of a JPEG, PNG, WebP or TIFF, from its headers alone (no pixels are
/// decoded; the probe's copy of the file is gone before the real decode starts). A missing,
/// unknown or unreadable value means no transform: a damaged tag never fails an import.
fn exif_orientation(bytes: &[u8]) -> Orientation {
    let probe = || image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_decoder().ok()?.orientation().ok();
    probe().unwrap_or(Orientation::NoTransforms)
}

/// Whether `orientation` turns the picture onto its side (the four transposing EXIF
/// values), so the size it reports is the stored size swapped.
fn transposes(orientation: Orientation) -> bool {
    matches!(orientation, Orientation::Rotate90 | Orientation::Rotate90FlipH | Orientation::Rotate270 | Orientation::Rotate270FlipH)
}

/// The size [`StillSource::decode`] would report for the still `name` in `bytes`, and
/// the orientation its decoder would apply, read from the file's headers alone: no
/// picture is decoded and nothing is retained, so a caller that only needs to compare
/// geometry (the engine's load-time still migration) never pays for a decode. The
/// dispatch mirrors the open path, format by format, and each format's answer comes
/// from the same header its decoder reads. `None` when the file is not a still we
/// open or its geometry cannot be read without decoding: Radiance HDR, whose
/// resolution line only its decoder reads. An HDR picture is never turned by its
/// decoder, so its stored size is the size an import recorded; skipping it here can
/// only miss a file that changed size on disk after it was imported. PhotoCraft's dimensions
/// come from its embedded PNG, which requires opening the bundle.
pub fn probe_geometry(name: &str, bytes: &[u8]) -> Option<(u32, u32, Orientation)> {
    if avif::sniff(bytes) {
        let (w, h) = craft_image_codecs::probe_size(bytes).ok()?;
        return (u64::from(w) * u64::from(h) <= MAX_PIXELS).then_some((w, h, Orientation::NoTransforms));
    }
    if exr::sniff(bytes) {
        return exr::geometry(name, bytes);
    }
    if hdr::sniff(bytes) || pcraft::sniff(name, bytes) {
        return None;
    }
    if dng::sniff(bytes) {
        return dng::geometry(bytes);
    }
    if crate::dpx::sniff(bytes) {
        return crate::dpx::geometry(bytes);
    }
    if crate::tga::sniff(name, bytes) {
        return crate::tga::geometry(bytes);
    }
    if psd::sniff(bytes) {
        return psd::geometry(bytes);
    }
    if ycbcr_tiff::sniff(bytes) {
        return ycbcr_tiff::geometry(bytes);
    }
    if !sniff(name, bytes) {
        return None;
    }
    // The remaining formats decode through the image crate: dimensions and EXIF
    // Orientation from its headers, under the same pixel ceiling the decode enforces.
    if check_pixel_count(name, bytes).is_err() {
        return None;
    }
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()?;
    let orientation = exif_orientation(bytes);
    let (w, h) = if transposes(orientation) { (h, w) } else { (w, h) };
    Some((w, h, orientation))
}

/// Bounded `Read + Seek` adapter over a [`crate::ByteReader`], capping cumulative bytes
/// read so a damaged header cannot force an unbounded read.
struct BoundedReader<'a> {
    inner: &'a dyn crate::ByteReader,
    pos: u64,
    remaining: u64,
}

impl<'a> BoundedReader<'a> {
    fn new(inner: &'a dyn crate::ByteReader, budget: u64) -> Self {
        Self { inner, pos: 0, remaining: budget }
    }
}

impl std::io::Read for BoundedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let avail = self.inner.len().saturating_sub(self.pos);
        let want = (buf.len() as u64).min(avail).min(self.remaining) as usize;
        if want == 0 {
            return if avail == 0 { Ok(0) } else { Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "still header probe exceeded read budget")) };
        }
        self.inner.read_at(self.pos, &mut buf[..want])?;
        self.pos += want as u64;
        self.remaining -= want as u64;
        Ok(want)
    }
}

impl std::io::Seek for BoundedReader<'_> {
    fn seek(&mut self, style: std::io::SeekFrom) -> std::io::Result<u64> {
        let len = self.inner.len();
        let next = match style {
            std::io::SeekFrom::Start(n) => i128::from(n),
            std::io::SeekFrom::End(n) => i128::from(len) + i128::from(n),
            std::io::SeekFrom::Current(n) => i128::from(self.pos) + i128::from(n),
        };
        if next < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = u64::try_from(next).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek overflow"))?;
        Ok(self.pos)
    }
}

/// Like [`probe_geometry`], reading only bounded header bytes from `r` instead of
/// requiring the whole file in memory. Large stills (e.g. >64 MiB uncompressed TIFFs,
/// even with an IFD at the end of the file) are probed via `Read + Seek` without
/// reading pixel data or rejecting by total file size.
pub fn probe_geometry_reader(name: &str, r: &dyn crate::ByteReader) -> Option<(u32, u32, Orientation)> {
    const SNIFF_MAX: u64 = 64 * 1024;
    const HEADER_PREFIX_MAX: u64 = 1024 * 1024;
    const HEADER_READ_BUDGET: u64 = 16 * 1024 * 1024;

    let len = r.len();
    if len <= SNIFF_MAX {
        let mut buf = vec![0u8; usize::try_from(len).ok()?];
        r.read_at(0, &mut buf).ok()?;
        return probe_geometry(name, &buf);
    }

    let mut prefix = vec![0u8; SNIFF_MAX as usize];
    r.read_at(0, &mut prefix).ok()?;
    if hdr::sniff(&prefix) || pcraft::sniff(name, &prefix) {
        return None;
    }
    if exr::sniff(&prefix)
        || avif::sniff(&prefix)
        || dng::sniff(&prefix)
        || crate::dpx::sniff(&prefix)
        || crate::tga::sniff(name, &prefix)
        || psd::sniff(&prefix)
        || ycbcr_tiff::sniff(&prefix)
    {
        let cap = usize::try_from(len.min(HEADER_PREFIX_MAX)).ok()?;
        if cap > prefix.len() {
            prefix.resize(cap, 0);
            r.read_at(0, &mut prefix).ok()?;
        }
        if len > HEADER_PREFIX_MAX && avif::sniff(&prefix) {
            // The shared size probe validates every box in its input. Keep complete
            // metadata when the read budget ends partway through a sized media payload.
            for entry in craft_media::isobmff::boxes::boxes(&prefix).allow_truncated() {
                let entry = entry.ok()?;
                if entry.truncated && entry.kind == b"mdat" {
                    return probe_geometry(name, &prefix[..entry.offset]);
                }
            }
        }
        return probe_geometry(name, &prefix);
    }
    if !sniff(name, &prefix) {
        return None;
    }

    let mut dec =
        image::ImageReader::new(std::io::BufReader::new(BoundedReader::new(r, HEADER_READ_BUDGET))).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = dec.dimensions();
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let orientation = dec.orientation().ok().unwrap_or(Orientation::NoTransforms);
    let (w, h) = if transposes(orientation) { (h, w) } else { (w, h) };
    Some((w, h, orientation))
}

pub struct StillSource {
    info: MediaInfo,
    frame: Arc<VideoFrame>,
    /// The EXIF Orientation the decoder applied to this picture (see [`Raster::orientation`]).
    orientation: Orientation,
}

impl StillSource {
    pub fn decode(name: &str, bytes: &[u8]) -> Result<Self> {
        if hdr::sniff(bytes) {
            return hdr::still(name, bytes);
        }
        let s = decode_frame(name, bytes)?;
        let orientation = s.orientation;
        Ok(Self::from_frame(name, s, bytes.len() as u64).with_orientation(orientation))
    }

    /// Record the orientation the decoder applied; `from_rgba` pictures are already
    /// upright, so they keep `NoTransforms`.
    fn with_orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    pub fn from_rgba(name: &str, w: u32, h: u32, rgba: Vec<u8>, has_alpha: bool, file_size: u64) -> Self {
        let frame = VideoFrame::rgba8(w, h, rgba);
        Self::from_frame(name, StillFrame { frame, has_alpha, orientation: Orientation::NoTransforms }, file_size)
    }

    fn from_frame(name: &str, still: StillFrame, file_size: u64) -> Self {
        let codec = name.rsplit('.').next().unwrap_or("image").to_ascii_uppercase();
        let info = MediaInfo {
            name: name.to_string(),
            kind: MediaKind::Still,
            duration: DEFAULT_STILL_DURATION,
            video: Some(VideoStreamInfo {
                width: still.frame.width,
                height: still.frame.height,
                frame_rate: FrameRate::FPS_29_97,
                par: (1, 1),
                codec,
                pixel_format: still.pixel_format(),
                color: filmcraft_color::ColorInfo::SRGB_FULL,
                has_alpha: still.has_alpha,
                bitrate: None,
                hdr: None,
                color_assumed: None,
                dolby_vision: None,
                dolby_vision_switches: false,
            }),
            audio_streams: Vec::new(),
            container: "Image".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: Some(file_size),
        };
        Self { info, frame: Arc::new(still.frame), orientation: Orientation::NoTransforms }
    }
}

impl MediaSource for StillSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn still_orientation(&self) -> Orientation {
        self.orientation
    }
    fn video_frame(&self, _req: FrameRequest) -> Result<Arc<VideoFrame>> {
        Ok(self.frame.clone())
    }
    fn audio(&self, _start: i64, _frames: usize, _sample_rate: u32) -> Result<filmcraft_frame::AudioBuffer> {
        Err(MediaError::NoStream("audio"))
    }
}

#[cfg(test)]
mod tests {
    use super::fits_16_bits;

    #[test]
    fn stills_keep_16_bits_up_to_134_megapixels() {
        assert!(fits_16_bits(16_384, 8_192));
        assert!(!fits_16_bits(16_384, 8_193));
        assert!(!fits_16_bits(u32::MAX, u32::MAX));
    }
}
