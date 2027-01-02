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

pub(super) fn decode(name: &str, bytes: &[u8]) -> Result<Raster> {
    let limits = Limits::new(u32::MAX, u32::MAX, MAX_PIXELS, MAX_PIXELS * 4);
    let options = DecodeOptions { limits, ..DecodeOptions::default() };
    let error = |err| MediaError::Decode(format!("{name}: AVIF: {err}"));
    let image = decode_as_with(Format::Avif, bytes, &options).map_err(error)?;
    // The decoder already applied the container crop and orientation. Convert to the
    // same straight sRGB representation for stills and every frame of a sequence.
    let rgba = image.to_display_rgba8(craft_cms::builtin::srgb(), craft_cms::TransformOptions::default(), &limits).map_err(error)?;
    Ok(Raster {
        width: image.width(),
        height: image.height(),
        has_alpha: rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 255),
        rgba,
        orientation: Orientation::NoTransforms,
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
