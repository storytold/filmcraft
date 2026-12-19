//! OpenEXR stills (and the frames of EXR image sequences), decoded by `craft-exr`: scan-line and
//! tiled parts, single- or multi-part files, with every compression it reads (none, RLE, ZIPS, ZIP,
//! PIZ, PXR24, B44, B44A, DWAA and DWAB) and half, float or uint channels.
//!
//! What FilmCraft shows, and how, is decided here:
//!
//! - The picture is the file's main picture by the OpenEXR convention
//!   ([`craft_exr::channels::main_picture`]): the unprefixed R, G, B (and A) of the first part
//!   that has all three, else the unprefixed Y (and A). Failing both, the first part with any
//!   unprefixed R, G or B is shown with its missing colour channels at 0. A file of named layers
//!   only, or of other channels only, is refused with a clear error, and so are deep parts,
//!   luminance / chroma (RY, BY) files and subsampled channels.
//! - R, G, B and A become the frame's channels (missing alpha is opaque); a luminance-only
//!   picture (Y) is shown grey. EXR values are scene-linear with premultiplied alpha, which is
//!   exactly the compositor's working format, so the frame keeps them as 32-bit floats (values
//!   above 1.0 survive into effects and colour work). NaN becomes 0, colour is kept within the
//!   half range and alpha within 0–1.
//! - The display window is the frame; pixels of the data window outside it are cut, and the parts
//!   of it the data window does not cover are transparent.

#[cfg(test)]
mod inflate;

use std::collections::HashSet;
use std::sync::Arc;

use craft_exr::channels::{ColorLayout, main_picture, part_channel_name};
use craft_exr::decode::{self as cx, Limits, PartInfo, SampleType, Window};
use filmcraft_color::{ColorInfo, Transfer};
use filmcraft_frame::VideoFrame;
use filmcraft_time::FrameRate;
use image::metadata::Orientation;
use rayon::prelude::*;

use super::{DEFAULT_STILL_DURATION, StillSource};
use crate::{MediaError, MediaInfo, MediaKind, Result, VideoStreamInfo};

/// Magic number at the start of every OpenEXR file (20000630 little-endian).
const MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];

/// Largest data or display window we decode, in pixels (each takes 16 bytes as RGBA floats).
const MAX_PIXELS: u64 = 1 << 26;
/// Most memory the decode holds: the decoded display-window planes and the RGBA frame built
/// from them. 2 GiB: an 8K RGBA f32 plate is 566 MB, and its four planes as much again.
const MAX_DECODED_BYTES: usize = 2 << 30;
/// Most channels the shown part may declare.
const MAX_CHANNELS: usize = 1024;
/// Largest decompressed block (a scan-line group or a tile, every channel of it) we decode. The
/// `exr` crate decompresses up to its thread count plus two blocks at once, so this also bounds
/// that memory: 64 MiB is an 8K ZIP block of 256 half or 128 float channels.
const MAX_BLOCK_BYTES: usize = 64 << 20;

/// Whether `b` starts like an OpenEXR file.
pub fn sniff(b: &[u8]) -> bool {
    b.starts_with(&MAGIC)
}

/// The colour of EXR frames: scene-linear light, Rec.709 primaries.
const LINEAR_709: ColorInfo = ColorInfo { transfer: Transfer::Linear, ..ColorInfo::SRGB_FULL };

/// A decoded EXR picture.
pub struct Decoded {
    /// Premultiplied linear RGBA floats, display-window sized.
    pub frame: VideoFrame,
    /// Whether any pixel is not fully opaque.
    pub has_alpha: bool,
    /// For the media info, e.g. "RGBA 16-bit float".
    pub pixel_format: String,
}

/// The size [`still`] reports for this file, from its headers alone: the shown part's display
/// window, which is the frame the decoder produces.
pub fn geometry(name: &str, bytes: &[u8]) -> Option<(u32, u32, Orientation)> {
    let picture = picture(name, cx::parts(bytes, &limits()).ok()?).ok()?;
    let (w, h) = size(picture.info.display_window)?;
    Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?, Orientation::NoTransforms))
}

/// Open an EXR file as a still.
pub fn still(name: &str, bytes: &[u8]) -> Result<StillSource> {
    let d = decode(name, bytes)?;
    let info = MediaInfo {
        name: name.to_string(),
        kind: MediaKind::Still,
        duration: DEFAULT_STILL_DURATION,
        video: Some(VideoStreamInfo {
            width: d.frame.width,
            height: d.frame.height,
            frame_rate: FrameRate::FPS_29_97,
            par: (1, 1),
            codec: "EXR".into(),
            pixel_format: d.pixel_format,
            color: LINEAR_709,
            has_alpha: d.has_alpha,
            bitrate: None,
            hdr: None,
            color_assumed: None,
            dolby_vision: None,
            dolby_vision_switches: false,
            field_order: None,
        }),
        audio_streams: Vec::new(),
        container: "Image".into(),
        start_timecode: None,
        drop_frame_timecode: false,
        file_size: Some(bytes.len() as u64),
    };
    Ok(StillSource { info, frame: Arc::new(d.frame), orientation: Orientation::NoTransforms })
}

/// What a file may ask the header reader for: our pixel cap and `craft-exr`'s other defaults, but no
/// byte budget. The header pass charges 4 bytes for every sample every part declares, channels we
/// never decode included, and allocates nothing; what the decode allocates is bounded by
/// [`MAX_DECODED_BYTES`] and [`MAX_BLOCK_BYTES`], and `craft-exr`'s file-size check still applies.
fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_pixels = MAX_PIXELS;
    limits.max_bytes = u64::MAX;
    limits
}

/// The largest decompressed block of part `index`, from its header: a tile, or a scan-line group
/// across the data window (cut to the window, as the decoder does).
fn block_bytes(b: &[u8], index: usize) -> Option<usize> {
    use exr::meta::{BlockDescription, MetaData};
    let meta = MetaData::read_from_buffered(std::io::Cursor::new(b), false).ok()?;
    let h = meta.headers.get(index)?;
    let (w, ht) = (h.layer_size.0, h.layer_size.1);
    let pixels = match h.blocks {
        BlockDescription::Tiles(t) => t.tile_size.0.min(w).checked_mul(t.tile_size.1.min(ht)),
        BlockDescription::ScanLines => h.compression.scan_lines_per_block().min(ht).checked_mul(w),
    }?;
    pixels.checked_mul(h.channels.bytes_per_pixel)
}

/// A window's width and height, when it is not empty and holds at most [`MAX_PIXELS`].
fn size(w: Window) -> Option<(usize, usize)> {
    let pixels = u64::from(w.width) * u64::from(w.height);
    (pixels > 0 && pixels <= MAX_PIXELS).then_some((w.width as usize, w.height as usize))
}

fn exr_error(name: &str, e: cx::Error) -> MediaError {
    match e {
        cx::Error::Unsupported(m) | cx::Error::LimitExceeded(m) => MediaError::Unsupported(format!("{name}: OpenEXR {m}")),
        e => MediaError::Decode(format!("{name}: {e}")),
    }
}

/// Where the shown part's colour comes from.
struct Picture {
    info: PartInfo,
    /// Indices into `info.channels` of R, G, B and A.
    slots: [Option<usize>; 4],
    /// Index of Y, shown grey, when there is no R, G or B.
    grey: Option<usize>,
}

impl Picture {
    /// The channels decoded, each with its frame slot (0–3 R, G, B, A; `None` grey).
    fn targets(&self) -> impl Iterator<Item = (usize, Option<usize>)> + '_ {
        let slots = self.slots.iter().enumerate().filter_map(|(slot, c)| Some(((*c)?, Some(slot))));
        slots.chain(self.grey.map(|c| (c, None)))
    }

    fn rgb(&self) -> bool {
        self.slots[..3].iter().any(Option::is_some)
    }
}

/// The part and channels FilmCraft shows (see the module docs).
fn picture(name: &str, parts: Vec<PartInfo>) -> Result<Picture> {
    let main = main_picture(parts.iter().map(|p| p.channels.iter().map(|c| c.name.as_str())));
    let partial = || parts.iter().position(|p| p.channels.iter().any(|c| matches!(c.name.as_str(), "R" | "G" | "B")));
    let Some(info) = main.as_ref().map(|(part, _, _)| *part).or_else(partial).and_then(|i| parts.into_iter().nth(i)) else {
        return Err(MediaError::Unsupported(format!("{name}: EXR has no R, G, B or Y channel")));
    };
    if info.channels.len() > MAX_CHANNELS {
        return Err(MediaError::Decode(format!("{name}: EXR has too many channels")));
    }
    let find = |n: &str| info.channels.iter().position(|c| c.name == n);
    if find("RY").is_some() || find("BY").is_some() {
        return Err(MediaError::Unsupported(format!("{name}: luminance / chroma OpenEXR is not supported yet")));
    }
    let (slots, grey) = match main {
        // the channels the convention picked, so a part's Y is not traded for a lone R beside it
        Some((_, layout, c)) => {
            let at = |i: usize| c.get(i).copied();
            match layout {
                ColorLayout::Rgba | ColorLayout::Rgb => ([at(0), at(1), at(2), at(3)], None),
                ColorLayout::YA => ([None, None, None, at(1)], at(0)),
                ColorLayout::Y => ([None; 4], at(0)),
            }
        }
        // no main picture: the first part with any R, G or B, its missing colours at 0
        None => ([find("R"), find("G"), find("B"), find("A")], None),
    };
    Ok(Picture { info, slots, grey })
}

/// A sample as a finite float (NaN → 0, infinities → the half range).
fn finite(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-65504.0, 65504.0) }
}

/// The display-window rows and columns the data window covers, as half-open ranges.
fn covered(data: Window, display: Window) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let span = |d0: i32, dn: u32, f0: i32, fnum: u32| {
        let start = i64::from(d0) - i64::from(f0);
        let end = start + i64::from(dn);
        let clamp = |v: i64| v.clamp(0, i64::from(fnum)) as usize;
        clamp(start)..clamp(end)
    };
    (span(data.x, data.width, display.x, display.width), span(data.y, data.height, display.y, display.height))
}

/// Decode an EXR file into premultiplied linear RGBA floats.
pub fn decode(name: &str, b: &[u8]) -> Result<Decoded> {
    if !sniff(b) {
        return Err(MediaError::Decode(format!("{name}: EXR magic number")));
    }
    let picture = picture(name, cx::parts(b, &limits()).map_err(|e| exr_error(name, e))?)?;
    let info = &picture.info;
    let (fw, fh) = size(info.display_window).ok_or_else(|| MediaError::Decode(format!("{name}: EXR display window size")))?;
    if block_bytes(b, info.index).is_none_or(|n| n > MAX_BLOCK_BYTES) {
        return Err(MediaError::Unsupported(format!("{name}: EXR blocks exceed the {MAX_BLOCK_BYTES}-byte limit")));
    }
    let kept = picture.targets().count();
    let decoded_bytes = (fw * fh).checked_mul((4 + kept) * std::mem::size_of::<f32>());
    if decoded_bytes.is_none_or(|n| n > MAX_DECODED_BYTES) {
        return Err(MediaError::Unsupported(format!("{name}: EXR decoded buffers exceed the {MAX_DECODED_BYTES}-byte limit")));
    }
    let channel = |c: usize| info.channels.get(c).map_or("", |ch| ch.name.as_str());
    // an empty part name is no prefix, as the decoder reads it
    let prefix = info.name.as_deref().filter(|n| !n.is_empty());
    let qualified = |c: usize| part_channel_name(prefix, channel(c));
    let keep: HashSet<String> = picture.targets().map(|(c, _)| qualified(c)).collect();
    let mut decode_limits = limits();
    decode_limits.max_bytes = MAX_DECODED_BYTES as u64;
    let part = cx::decode_display_part(b, info.index, &|n| keep.contains(n), &|_| 0.0, &decode_limits).map_err(|e| exr_error(name, e))?;
    let plane = |c: usize| {
        let n = qualified(c);
        part.channels.iter().find(|p| p.name == n).map(|p| p.samples.as_slice()).filter(|s| s.len() == fw * fh)
    };
    let mut planes: Vec<(&[f32], Option<usize>)> = Vec::with_capacity(kept);
    for (c, slot) in picture.targets() {
        planes.push((plane(c).ok_or_else(|| MediaError::Decode(format!("{name}: EXR channel {} was not decoded", channel(c))))?, slot));
    }
    let alpha = picture.slots[3].is_some();
    let (xs, ys) = covered(info.data_window, info.display_window);
    let mut px = vec![0f32; fw * fh * 4];
    px.par_chunks_mut(fw * 4).enumerate().for_each(|(y, row)| {
        let pixels = row.as_chunks_mut::<4>().0;
        if !alpha
            && ys.contains(&y)
            && let Some(inside) = pixels.get_mut(xs.clone())
        {
            inside.iter_mut().for_each(|p| p[3] = 1.0);
        }
        for &(samples, slot) in &planes {
            let Some(line) = samples.get(y * fw..(y + 1) * fw) else { continue };
            for (p, &v) in pixels.iter_mut().zip(line) {
                match slot {
                    Some(3) => p[3] = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) },
                    Some(k) => p[k] = finite(v),
                    None => {
                        let v = finite(v);
                        p[..3].fill(v);
                    }
                }
            }
        }
    });
    let has_alpha = px.par_chunks(4).any(|p| p[3] < 1.0);
    let depth = picture.targets().filter_map(|(c, _)| info.channels.get(c).map(|ch| ch.sample)).max_by_key(|s| match s {
        SampleType::F16 => 0,
        SampleType::U32 => 1,
        SampleType::F32 => 2,
    });
    let depth = match depth {
        Some(SampleType::F32) => "32-bit float",
        Some(SampleType::U32) => "32-bit integer",
        _ => "16-bit float",
    };
    let layout = match (alpha, picture.rgb()) {
        (true, _) => "RGBA",
        (false, true) => "RGB",
        (false, false) => "Y",
    };
    let (Ok(w), Ok(h)) = (u32::try_from(fw), u32::try_from(fh)) else {
        return Err(MediaError::Decode(format!("{name}: EXR display window size")));
    };
    let mut frame = VideoFrame::rgba_f32(w, h, px);
    frame.color = LINEAR_709;
    Ok(Decoded { frame, has_alpha, pixel_format: format!("{layout} {depth}") })
}

#[cfg(test)]
mod tests;
