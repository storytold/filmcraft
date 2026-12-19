//! Radiance HDR (`.hdr`, `.pic`) stills, read from Greg Ward's public RGBE format description
//! ("Real Pixels", Graphics Gems II): a text header (`#?RADIANCE` or `#?RGBE`, `FORMAT=32-bit_rle_rgbe`),
//! a blank line, a resolution line (`-Y h +X w` and the seven other axis orders), then one RGBE
//! pixel (shared exponent) per sample, flat, in the old run-length form or in the "new" per-channel
//! run-length form (scan lines of 8 to 32767 pixels). RGBE is scene-linear light, so the frame keeps
//! 32-bit floats (values above 1.0 survive into effects and colour work). The `EXPOSURE` and
//! `PRIMARIES` header lines are not applied, which is what other readers do too; the XYZE colour
//! format is refused.

use std::sync::Arc;

use filmcraft_color::{ColorInfo, Transfer};
use filmcraft_frame::VideoFrame;
use filmcraft_time::FrameRate;
use image::metadata::Orientation;

use super::{DEFAULT_STILL_DURATION, StillSource};
use crate::{MediaError, MediaInfo, MediaKind, Result, VideoStreamInfo};

/// Largest picture we decode (each pixel takes 16 bytes as RGBA floats).
const MAX_PIXELS: u64 = 1 << 26;
/// Widest or tallest picture we decode: validation expands one scan line into a scratch buffer
/// of that many pixels before the whole picture is checked.
const MAX_AXIS: usize = 1 << 15;
/// Longest header we read (real ones are a few hundred bytes).
const MAX_HEADER: usize = 64 << 10;

/// The colour of HDR frames: scene-linear light, Rec.709 primaries.
const LINEAR_709: ColorInfo = ColorInfo { transfer: Transfer::Linear, ..ColorInfo::SRGB_FULL };

/// Whether `b` starts like a Radiance picture.
pub fn sniff(b: &[u8]) -> bool {
    craft_hdr::sniff(b)
}

fn err(name: &str, what: &str) -> MediaError {
    MediaError::Decode(format!("{name}: Radiance HDR: {what}"))
}

/// Open a Radiance picture as a still.
pub fn still(name: &str, bytes: &[u8]) -> Result<StillSource> {
    let frame = decode(name, bytes)?;
    let info = MediaInfo {
        name: name.to_string(),
        kind: MediaKind::Still,
        duration: DEFAULT_STILL_DURATION,
        video: Some(VideoStreamInfo {
            width: frame.width,
            height: frame.height,
            frame_rate: FrameRate::FPS_29_97,
            par: (1, 1),
            codec: "HDR".into(),
            pixel_format: "RGB 32-bit float (RGBE)".into(),
            color: LINEAR_709,
            has_alpha: false,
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
    Ok(StillSource { info, frame: Arc::new(frame), orientation: orientation(bytes) })
}

/// The Radiance resolution line's axis order, as the orientation the decoder applies when it
/// turns the stored scan lines upright. `NoTransforms` when the line can't be read.
pub(crate) fn orientation(b: &[u8]) -> Orientation {
    let Some(line) = resolution_line(b) else { return Orientation::NoTransforms };
    let mut parts = line.split_whitespace();
    let (Some(major), Some(_), Some(minor), Some(_)) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Orientation::NoTransforms;
    };
    let (major, minor) = (major.as_bytes(), minor.as_bytes());
    if major.len() != 2 || minor.len() != 2 {
        return Orientation::NoTransforms;
    }
    let major_plus = major[0] == b'+';
    let minor_plus = minor[0] == b'+';
    match (major[1], minor[1]) {
        (b'Y', b'X') => match (major_plus, minor_plus) {
            (false, true) => Orientation::NoTransforms,
            (false, false) => Orientation::FlipHorizontal,
            (true, true) => Orientation::FlipVertical,
            (true, false) => Orientation::Rotate180,
        },
        (b'X', b'Y') => match (major_plus, minor_plus) {
            (true, false) => Orientation::Rotate90FlipH,
            (true, true) => Orientation::Rotate270,
            (false, false) => Orientation::Rotate90,
            (false, true) => Orientation::Rotate270FlipH,
        },
        _ => Orientation::NoTransforms,
    }
}

/// Without its trailing carriage returns.
fn trim_cr(mut line: &[u8]) -> &[u8] {
    while let Some(rest) = line.strip_suffix(b"\r") {
        line = rest;
    }
    line
}

/// The resolution line after the header's blank line, without its trailing carriage returns.
fn resolution_line(b: &[u8]) -> Option<String> {
    let mut lines = b.split(|&c| c == b'\n').skip(1).map(trim_cr);
    for line in lines.by_ref() {
        if line.is_empty() {
            return lines.next().map(|line| String::from_utf8_lossy(line).into_owned());
        }
    }
    None
}

/// Decode through the shared codec, retaining FilmCraft's image and scratch limits.
pub fn decode(name: &str, b: &[u8]) -> Result<VideoFrame> {
    let mut limits = craft_hdr::Limits::default();
    limits.max_pixels = MAX_PIXELS;
    limits.max_axis = MAX_AXIS as u32;
    limits.max_header = MAX_HEADER;
    let picture = craft_hdr::decode_rgba(b, &limits).map_err(|error| match error {
        craft_hdr::Error::LimitExceeded("axis length" | "pixel count") => err(name, "picture size out of range"),
        other => err(name, &other.to_string()),
    })?;
    let mut frame = VideoFrame::rgba_f32(picture.width, picture.height, picture.rgba);
    frame.color = LINEAR_709;
    Ok(frame)
}

#[cfg(test)]
use craft_hdr::rgbe_to_linear as rgbe;

#[cfg(test)]
mod tests;
