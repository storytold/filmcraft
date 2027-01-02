//! Single-frame formats and true per-channel depth, separate from sequence export settings.
use crate::{ExportError, Format, Result};
use craft_image_codecs::{ChannelLayout, Image as CodecImage};
use filmcraft_render::Image;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StillFormat {
    Png,
    Tiff,
    Bmp,
    Jpeg,
    Jxl,
}
impl StillFormat {
    pub const ALL: [Self; 5] = [Self::Png, Self::Jpeg, Self::Tiff, Self::Bmp, Self::Jxl];
    pub fn parse(name: &str) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "png" => Ok(Self::Png),
            "jxl" => Ok(Self::Jxl),
            "tif" | "tiff" => Ok(Self::Tiff),
            "bmp" => Ok(Self::Bmp),
            "jpg" | "jpeg" => Ok(Self::Jpeg),
            _ => Err(ExportError::Unsupported("still format must be png, jpeg, tiff, bmp or jxl".into())),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jxl => "JPEG XL",
            Self::Tiff => "TIFF",
            Self::Bmp => "BMP",
            Self::Jpeg => "JPEG",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jxl => "jxl",
            Self::Tiff => "tiff",
            Self::Bmp => "bmp",
            Self::Jpeg => "jpg",
        }
    }
    pub fn supports_16(self) -> bool {
        matches!(self, Self::Png | Self::Tiff | Self::Jxl)
    }
}

/// Encode the straight sRGB samples from Export Frame or the opaque CLI preview.
pub fn encode_jxl_rgba8(w: u32, h: u32, rgba: Vec<u8>) -> Result<Vec<u8>> {
    encode_jxl(CodecImage::from_u8(w, h, ChannelLayout::Rgba, rgba))
}

fn encode_jxl(image: std::result::Result<CodecImage, craft_image_codecs::CodecError>) -> Result<Vec<u8>> {
    image
        .and_then(|image| craft_image_codecs::encode(&image, craft_image_codecs::Format::Jxl, &Default::default()))
        .map_err(|e| ExportError::Encode(e.to_string()))
}

/// Quantize the original float image directly, never pad an 8-bit image to 16 bits.
pub fn encode(image: &Image, format: StillFormat, depth: u8) -> Result<Vec<u8>> {
    if !matches!(depth, 8 | 16) || (depth == 16 && !format.supports_16()) {
        return Err(ExportError::Unsupported("16-bit stills require PNG, TIFF or JPEG XL; JPEG and BMP support 8 bits per channel".into()));
    }
    let bad = || ExportError::Encode("invalid still image dimensions or pixel buffer".into());
    let w = u32::try_from(image.w).map_err(|_| bad())?;
    let h = u32::try_from(image.h).map_err(|_| bad())?;
    filmcraft_project::validate_frame_size(w, h).map_err(|_| bad())?;
    let samples = image.w.checked_mul(image.h).and_then(|n| n.checked_mul(4)).ok_or_else(bad)?;
    if image.px.len() != samples {
        return Err(bad());
    }
    let err = |e: image::ImageError| ExportError::Encode(e.to_string());
    if depth == 8 {
        let rgba = image.to_rgba8();
        if format == StillFormat::Jpeg {
            let rgb: Vec<u8> = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| {
                    let [r, g, b, _] = *p;
                    [r, g, b]
                })
                .collect();
            let mut out = Vec::new();
            image::ImageEncoder::write_image(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95), &rgb, w, h, image::ExtendedColorType::Rgb8)
                .map_err(err)?;
            return Ok(out);
        }
        let f = match format {
            StillFormat::Png => Format::PngSequence,
            StillFormat::Tiff => Format::TiffSequence,
            StillFormat::Jxl => return encode_jxl_rgba8(w, h, rgba),
            _ => Format::BmpSequence,
        };
        // 8-bit TIFF and BMP stay RGB, as Export Frame wrote them before; PNG, JPEG XL and 16-bit output keep alpha.
        return crate::encode_still(f, rgba, w, h, format == StillFormat::Png);
    }
    let mut u16_samples = Vec::with_capacity(samples);
    for pixel in image.px.as_chunks::<4>().0 {
        let [r, g, b, a] = *pixel;
        let a = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
        let encode_channel = |v: f32| {
            let v = if a > 0.0 && v.is_finite() { filmcraft_color::linear_to_srgb(v / a).clamp(0.0, 1.0) } else { 0.0 };
            (v * 65535.0 + 0.5) as u16
        };
        u16_samples.extend_from_slice(&[encode_channel(r), encode_channel(g), encode_channel(b), (a * 65535.0 + 0.5) as u16]);
    }
    match format {
        StillFormat::Png => {
            let mut out = Vec::new();
            craft_png::write_16bit(&mut out, w, h, craft_png::Layout::Rgba, &u16_samples).map_err(|e| ExportError::Encode(e.to_string()))?;
            Ok(out)
        }
        StillFormat::Jxl => encode_jxl(CodecImage::from_u16(w, h, ChannelLayout::Rgba, &u16_samples)),
        StillFormat::Tiff => craft_tiff::plain::encode_rgba16(w, h, &u16_samples).map_err(|e| ExportError::Encode(e.to_string())),
        _ => Err(ExportError::Unsupported("16-bit still format".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jpeg_xl_uses_the_same_straight_rgba_samples_as_png_at_both_depths() {
        let img = Image {
            w: 3,
            h: 2,
            px: vec![0.101, 0.203, 0.307, 1.0, 0.05, 0.1, 0.15, 0.501, 0.0, 0.0, 0.0, 0.0, 0.2, 0.03, 0.1, 0.25, 0.7, 0.9, 0.15, 1.0, 0.35, 0.25, 0.45, 0.9],
        };
        for depth in [8, 16] {
            let png = image::load_from_memory(&encode(&img, StillFormat::Png, depth).unwrap()).unwrap();
            let samples = if depth == 8 {
                CodecImage::from_u8(3, 2, ChannelLayout::Rgba, png.into_rgba8().into_raw())
            } else {
                CodecImage::from_u16(3, 2, ChannelLayout::Rgba, png.into_rgba16().as_raw())
            }
            .unwrap();
            let expected = craft_image_codecs::encode(&samples, craft_image_codecs::Format::Jxl, &Default::default()).unwrap();
            assert_eq!(encode(&img, StillFormat::Jxl, depth).unwrap(), expected);
        }
    }

    #[test]
    fn sixteen_bit_stills_preserve_sub_eight_bit_precision_and_alpha() {
        let img = Image { w: 2, h: 1, px: vec![0.101, 0.203, 0.307, 1.0, 0.101 / 2.0, 0.203 / 2.0, 0.307 / 2.0, 0.5] };
        for format in [StillFormat::Png, StillFormat::Tiff] {
            let bytes = encode(&img, format, 16).unwrap();
            let decoded = image::load_from_memory(&bytes).unwrap();
            assert_eq!(decoded.color(), image::ColorType::Rgba16);
            let px = decoded.to_rgba16();
            let a = px.get_pixel(0, 0).0;
            let b = px.get_pixel(1, 0).0;
            assert_ne!(a[0] % 257, 0, "must not be padded 8-bit values");
            assert_eq!(&a[..3], &b[..3]);
            assert_eq!(b[3], 32768);
        }
    }
    #[test]
    fn sixteen_bit_tiff_matches_the_legacy_writer_bytes() {
        let img = Image { w: 2, h: 1, px: vec![1.0, 0.0, 1.0, 1.0, 0.0, 0.5, 0.0, 0.5] };
        let samples = [u16::MAX, 0, u16::MAX, u16::MAX, 0, u16::MAX, 0, 32768];
        let bytes: Vec<_> = samples.into_iter().flat_map(u16::to_ne_bytes).collect();
        let mut legacy = std::io::Cursor::new(Vec::new());
        image::ImageEncoder::write_image(image::codecs::tiff::TiffEncoder::new(&mut legacy), &bytes, 2, 1, image::ExtendedColorType::Rgba16).unwrap();

        assert_eq!(encode(&img, StillFormat::Tiff, 16).unwrap(), legacy.into_inner());
    }
    #[test]
    fn jpeg_and_bmp_are_eight_bit_and_invalid_buffers_are_errors() {
        let image = Image::filled(2, 2, [0.2, 0.3, 0.4, 1.0]);
        for format in [StillFormat::Jpeg, StillFormat::Bmp] {
            let bytes = encode(&image, format, 8).unwrap();
            assert_eq!(image::load_from_memory(&bytes).unwrap().color(), image::ColorType::Rgb8);
            assert!(encode(&image, format, 16).is_err());
        }
        assert!(encode(&Image { w: 2, h: 2, px: vec![] }, StillFormat::Png, 16).is_err());
        assert!(encode(&image, StillFormat::Png, 12).is_err());
    }
}
