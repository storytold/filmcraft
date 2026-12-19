//! Native AVIF stills. A numbered sequence consists of independent still files.

use craft_image_codecs::{DecodeOptions, Format, Limits, decode_as_with, ftyp_brands};
use image::metadata::Orientation;

use super::{MAX_PIXELS, Raster};
use crate::{MediaError, Result};

/// Recognise an AVIF major or compatible brand in the same prefix as the movie opener.
/// A timed sequence can advertise a primary still too. Leave that file on the movie path.
pub fn sniff(bytes: &[u8]) -> bool {
    if cfg!(target_arch = "wasm32") {
        return false;
    }
    let mut brands = ftyp_brands(&bytes[..bytes.len().min(crate::reader::HEAD_LEN)]);
    brands.clone().any(|b| b == b"avif") && !brands.any(|b| matches!(b, b"avis" | b"msf1"))
}

/// The four-character type and payload of each complete box in `data`.
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at.checked_add(8).is_some_and(|end| end <= data.len()) {
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap_or([0; 4]));
        let kind: [u8; 4] = data[at + 4..at + 8].try_into().unwrap_or([0; 4]);
        let (header, len) = if size == 1 {
            if at + 16 > data.len() {
                break;
            }
            let large = u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap_or([0; 8]));
            (16usize, usize::try_from(large).ok())
        } else if size == 0 {
            (8usize, Some(data.len() - at))
        } else {
            (8usize, Some(size as usize))
        };
        let Some(len) = len else { break };
        let Some(end) = at.checked_add(len).filter(|end| *end <= data.len()) else { break };
        if len < header {
            break;
        }
        out.push((kind, &data[at + header..end]));
        at = end;
    }
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).into_iter().find(|(k, _)| k == kind).map(|(_, payload)| payload)
}

#[derive(Clone, Copy)]
enum Transform {
    Rotate(u8),
    Mirror(u8),
}

/// The EXIF-equivalent orientation of the container `irot`/`imir` transforms the decoder applies
/// to the primary image item. Ordinary reads stay upright; coding reads recover row parity.
pub(super) fn orientation(bytes: &[u8]) -> Orientation {
    let Some(meta) = child(bytes, b"meta") else { return Orientation::NoTransforms };
    let Some(meta) = meta.get(4..) else { return Orientation::NoTransforms };
    // The decoder takes the last `pitm` box; keep a single-box file unchanged.
    let primary = boxes(meta)
        .into_iter()
        .rev()
        .find(|(kind, _)| kind == b"pitm")
        .and_then(|(_, p)| match p.first().copied()? {
            0 => Some(u32::from(u16::from_be_bytes([*p.get(4)?, *p.get(5)?]))),
            _ => Some(u32::from_be_bytes([*p.get(4)?, *p.get(5)?, *p.get(6)?, *p.get(7)?])),
        })
        .unwrap_or(1);
    let Some(iprp) = child(meta, b"iprp") else { return Orientation::NoTransforms };
    let mut props: Vec<Option<Transform>> = Vec::new();
    // The decoder collects the property boxes of every `ipco` in order.
    for (kind, ipco) in boxes(iprp) {
        if kind != *b"ipco" {
            continue;
        }
        for (kind, payload) in boxes(ipco) {
            props.push(if kind == *b"irot" {
                payload.first().map(|b| Transform::Rotate(b & 3))
            } else if kind == *b"imir" {
                payload.first().map(|b| Transform::Mirror(b & 1))
            } else {
                None
            });
        }
    }
    let mut mirror = false;
    let mut turns = 0u8;
    let mut apply = |t: Transform| match t {
        Transform::Rotate(angle) => {
            let cw = (4 - (angle & 3)) & 3;
            turns = (turns + cw) & 3;
        }
        Transform::Mirror(axis) => {
            turns = if axis & 1 == 0 { (6u8.wrapping_sub(turns)) & 3 } else { (4u8.wrapping_sub(turns)) & 3 };
            mirror = !mirror;
        }
    };
    // The decoder combines the primary item's associations from every `ipma` box in order.
    for (kind, ipma) in boxes(iprp) {
        if kind != *b"ipma" || ipma.len() < 8 {
            continue;
        }
        let version = ipma[0];
        let flags = u32::from_be_bytes([0, ipma[1], ipma[2], ipma[3]]);
        let count = u32::from_be_bytes(ipma[4..8].try_into().unwrap_or([0; 4])) as usize;
        let mut at = 8usize;
        for _ in 0..count {
            let id = if version < 1 {
                let Some(id) = ipma.get(at..at + 2).map(|b| u32::from(u16::from_be_bytes([b[0], b[1]]))) else { break };
                at += 2;
                id
            } else {
                let Some(id) = ipma.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) else { break };
                at += 4;
                id
            };
            let Some(&associations) = ipma.get(at) else { break };
            at += 1;
            for _ in 0..associations {
                let index = if flags & 1 != 0 {
                    let Some(index) = ipma.get(at..at + 2).map(|b| u32::from(u16::from_be_bytes([b[0], b[1]])) & 0x7fff) else { break };
                    at += 2;
                    index
                } else {
                    let Some(&index) = ipma.get(at) else { break };
                    at += 1;
                    u32::from(index & 0x7f)
                };
                if id == primary
                    && let Some(Some(t)) = index.checked_sub(1).and_then(|i| props.get(i as usize))
                {
                    apply(*t);
                }
            }
        }
    }
    match (mirror, turns) {
        (false, 0) => Orientation::NoTransforms,
        (false, 1) => Orientation::Rotate90,
        (false, 2) => Orientation::Rotate180,
        (false, 3) => Orientation::Rotate270,
        (true, 0) => Orientation::FlipHorizontal,
        (true, 1) => Orientation::Rotate270FlipH,
        (true, 2) => Orientation::FlipVertical,
        (true, 3) => Orientation::Rotate90FlipH,
        _ => Orientation::NoTransforms,
    }
}

pub(super) fn decode(name: &str, bytes: &[u8]) -> Result<Raster> {
    let limits = Limits::new(u32::MAX, u32::MAX, MAX_PIXELS, MAX_PIXELS * 4);
    let options = DecodeOptions { limits, ..DecodeOptions::default() };
    let error = |err| MediaError::Decode(format!("{name}: AVIF: {err}"));
    let image = decode_as_with(Format::Avif, bytes, &options).map_err(error)?;
    // The decoder already applied the container crop and orientation. Record the equivalent
    // orientation so coded reads can restore row parity, and convert to straight sRGB.
    let rgba = image.to_display_rgba8(craft_cms::builtin::srgb(), craft_cms::TransformOptions::default(), &limits).map_err(error)?;
    Ok(Raster {
        width: image.width(),
        height: image.height(),
        has_alpha: rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 255),
        rgba,
        orientation: orientation(bytes),
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn only_still_brands_select_the_avif_decoder() {
        assert!(sniff(b"\0\0\0\x18ftypmif1\0\0\0\0miafavif"));
        for prefix in [
            b"\0\0\0\x18ftypavis\0\0\0\0avifmiaf",
            b"\0\0\0\x18ftypavif\0\0\0\0msf1miaf",
            b"\0\0\0\x18ftypmif1\0\0\0\0heicmiaf",
            b"\0\0\0\x14ftypisomavifmp42avif",
        ] {
            assert!(!sniff(prefix));
        }
        assert!(crate::still::decode_raster("bad.avif", b"\0\0\0\x10ftypavif\0\0\0\0").is_err());
    }
}
