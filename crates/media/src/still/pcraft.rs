//! Read a PhotoCraft bundle's saved full-size composite as a still.

use std::path::Path;

use craft_doc::{Limits, RenditionKind, rendition};

use crate::{MediaError, Result};

pub(super) fn sniff(name: &str, bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") && Path::new(name).extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("pcraft"))
}

pub(super) fn full_composite(name: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    let composite = rendition(bytes, RenditionKind::Composite, &Limits::default()).map_err(|error| MediaError::Decode(format!("{name}: {error}")))?;
    let composite = composite.filter(|image| image.is_full_composite).ok_or_else(|| {
        MediaError::Unsupported(format!("{name}: the PhotoCraft project has no full-size composite. Export it as a PNG in PhotoCraft and import the PNG."))
    })?;
    if !composite.bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(MediaError::Decode(format!("{name}: the PhotoCraft full-size composite is not a PNG image")));
    }
    Ok(composite.bytes)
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

    fn png(pixels: &[u8], width: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes).write_image(pixels, width, 1, ExtendedColorType::Rgba8).unwrap();
        bytes
    }

    fn bundle(full: Option<&[u8]>) -> Arc<[u8]> {
        let mut writer = Writer::new();
        let declared = if full.is_some() { r#", "full_composite":"composite/full.png""# } else { "" };
        let manifest = format!(r#"{{"format_version":1,"generator":"FilmCraft test","document":{{}},"composite":"composite/preview.png"{declared}}}"#);
        writer.add("manifest.json", manifest.as_bytes(), Compression::Stored).unwrap();
        writer.add("composite/preview.png", &png(&[1, 2, 3, 255], 1), Compression::Stored).unwrap();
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
        let source = open_reader(name, Arc::new(MemReader(bundle(Some(&png(&pixels, 2))))), &[], &[]).unwrap();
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
}
