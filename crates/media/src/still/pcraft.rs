//! Read a PhotoCraft bundle's saved full-size composite as a still.

use std::path::Path;

use craft_doc::{Limits, RenditionKind, rendition};
use craft_image_codecs::{DecodeOptions, Format, decode_as_with};
use image::metadata::Orientation;

use super::{MAX_PIXELS, Raster};
use crate::{MediaError, Result};

pub(super) fn sniff(name: &str, bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") && Path::new(name).extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("pcraft"))
}

pub(super) fn decode(name: &str, bytes: &[u8]) -> Result<Raster> {
    let composite = rendition(bytes, RenditionKind::Composite, &Limits::default()).map_err(|error| MediaError::Decode(format!("{name}: {error}")))?;
    let composite = composite.filter(|image| image.is_full_composite).ok_or_else(|| {
        MediaError::Unsupported(format!("{name}: the PhotoCraft project has no full-size composite. Export it as a PNG in PhotoCraft and import the PNG."))
    })?;
    let max_alloc = image::Limits::default().max_alloc.unwrap_or(MAX_PIXELS * 4);
    let limits = craft_image_codecs::Limits::new(u32::MAX, u32::MAX, MAX_PIXELS, max_alloc);
    let options = DecodeOptions { limits, ..DecodeOptions::default() };
    let image = decode_as_with(Format::Png, &composite.bytes, &options)
        .map_err(|error| MediaError::Decode(format!("{name}: PhotoCraft full-size composite: {error}")))?;
    // The full-size PNG stores document-space samples. StillSource expects sRGB samples.
    let rgba = image
        .to_display_rgba8(craft_cms::builtin::srgb(), craft_cms::TransformOptions::default(), &limits)
        .map_err(|error| MediaError::Decode(format!("{name}: PhotoCraft composite color: {error}")))?;
    Ok(Raster { width: image.width(), height: image.height(), rgba, has_alpha: image.layout().has_alpha(), orientation: Orientation::NoTransforms })
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use craft_zip::{Compression, Writer};
    use filmcraft_frame::PixelData;
    use filmcraft_time::Tick;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    use crate::reader::{MemReader, open_reader};
    use crate::{FrameRequest, MediaError, MediaKind, is_importable};

    fn png(pixels: &[u8], width: u32, profile: Option<Vec<u8>>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = PngEncoder::new(&mut bytes);
        if let Some(profile) = profile {
            encoder.set_icc_profile(profile).unwrap();
        }
        encoder.write_image(pixels, width, 1, ExtendedColorType::Rgba8).unwrap();
        bytes
    }

    fn bundle(full: Option<&[u8]>) -> Arc<[u8]> {
        let mut writer = Writer::new();
        let declared = if full.is_some() { r#", "full_composite":"composite/full.png""# } else { "" };
        let manifest = format!(r#"{{"format_version":1,"generator":"FilmCraft test","document":{{}},"composite":"composite/preview.png"{declared}}}"#);
        writer.add("manifest.json", manifest.as_bytes(), Compression::Stored).unwrap();
        writer.add("composite/preview.png", &png(&[1, 2, 3, 255], 1, None), Compression::Stored).unwrap();
        if let Some(full) = full {
            writer.add("composite/full.png", full, Compression::Deflated).unwrap();
        }
        writer.finish().unwrap().into()
    }

    #[test]
    fn photocraft_bundle_imports_its_full_composite_as_a_still() {
        let name = "Title.PCRAFT";
        let pixels = [220, 30, 40, 128, 4, 50, 180, 255];
        assert!(is_importable(Path::new(name)));
        let source = open_reader(name, Arc::new(MemReader(bundle(Some(&png(&pixels, 2, None))))), &[], &[]).unwrap();
        assert_eq!(source.info().kind, MediaKind::Still);
        let video = source.info().video.as_ref().unwrap();
        assert_eq!((video.width, video.height, video.has_alpha), (2, 1, true));
        let frame = source.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        assert!(matches!(&frame.data, PixelData::Rgba8(rgba) if rgba.as_slice() == &pixels[..]));
    }

    #[test]
    fn photocraft_bundle_reports_when_it_has_only_a_preview() {
        let result = open_reader("Title.pcraft", Arc::new(MemReader(bundle(None))), &[], &[]);
        assert!(matches!(result, Err(MediaError::Unsupported(message)) if message.contains("has no full-size composite")));
    }

    #[test]
    fn photocraft_bundle_converts_display_p3_and_preserves_alpha() {
        let profile = craft_cms::Builtin::DisplayP3.profile().to_bytes().to_vec();
        let composite = png(&[150, 100, 75, 128], 1, Some(profile));
        let source = open_reader("Title.pcraft", Arc::new(MemReader(bundle(Some(&composite)))), &[], &[]).unwrap();
        let frame = source.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        let PixelData::Rgba8(rgba) = &frame.data else { panic!("the composite should open as RGBA8") };
        // The sRGB result for this in-gamut Display P3 sample, rounded to 8 bits.
        assert!(rgba[..3].iter().zip([159, 97, 70]).all(|(got, expected)| got.abs_diff(expected) <= 2), "{rgba:?}");
        assert_eq!(rgba[3], 128);
    }

    #[test]
    fn photocraft_bundle_reports_an_unreadable_color_profile() {
        let composite = png(&[150, 100, 75, 128], 1, Some(b"not an ICC profile".to_vec()));
        let result = open_reader("Title.pcraft", Arc::new(MemReader(bundle(Some(&composite)))), &[], &[]);
        assert!(matches!(result, Err(MediaError::Decode(message)) if message.contains("embedded ICC profile")));
    }
}
