//! VectorCraft `.vectorcraft` (and older `.drawcraft`) documents as still media.
//!
//! VectorCraft stores the encoded preview image of the first artboard in its JSON envelope. FilmCraft
//! reads that preview as a still (`craft-doc` handles the envelope, gzip and blob storage). The media
//! watcher reopens a changed `.vectorcraft` file like any other file-backed still, so a new save in
//! VectorCraft updates the project's items without re-importing them.

use std::path::Path;

use craft_doc::{Limits, RenditionKind, rendition};
use image::metadata::Orientation;

use super::{MAX_PIXELS, Raster};
use crate::{MediaError, Result};

pub(super) fn sniff(name: &str, bytes: &[u8]) -> bool {
    let extension = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vectorcraft") || ext.eq_ignore_ascii_case("drawcraft"));
    if !extension {
        return false;
    }
    craft_doc::sniff(bytes) == Some(craft_doc::Kind::VectorCraft) || bytes.starts_with(b"\x1f\x8b") || bytes.first() == Some(&b'{')
}

pub(super) fn decode(name: &str, bytes: &[u8]) -> Result<Raster> {
    let preview = rendition(bytes, RenditionKind::Thumbnail, &Limits::default()).map_err(|error| MediaError::Decode(format!("{name}: {error}")))?;
    let Some(preview) = preview else {
        return Err(MediaError::Unsupported(format!(
            "{name}: the VectorCraft document has no preview image. Save it with Preview enabled or export a PNG from VectorCraft."
        )));
    };
    if !preview.mime.to_ascii_lowercase().starts_with("image/") {
        return Err(MediaError::Unsupported(format!("{name}: the VectorCraft preview uses unsupported MIME type `{}`", preview.mime)));
    }
    super::check_pixel_count(name, &preview.bytes)?;
    let image = image::load_from_memory(&preview.bytes).map_err(|error| MediaError::Decode(format!("{name}: VectorCraft preview: {error}")))?;
    let width = image.width();
    let height = image.height();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(MediaError::Unsupported(format!("{name}: picture of {width} x {height} pixels is too large")));
    }
    let has_alpha = image.color().has_alpha();
    let rgba = image.into_rgba8();
    Ok(Raster { width, height, rgba: rgba.into_raw(), has_alpha, orientation: Orientation::NoTransforms })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use filmcraft_frame::PixelData;
    use filmcraft_time::Tick;

    use crate::reader::{MemReader, open_reader};
    use crate::{FrameRequest, MediaError, MediaKind, is_importable};

    const JSON_RED: &[u8] = br#"{"format":"vectorcraft","version":5,"generator":"VectorCraft test","preview":{"mime":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAAD0lEQVR4nGO4I6fxH4gbABJAA8RmfuX5AAAAAElFTkSuQmCC"},"document":{"artboards":[],"layers":[]},"images":{},"profiles":{}}"#;
    const JSON_GREEN: &[u8] = br#"{"format":"vectorcraft","version":5,"generator":"VectorCraft test","preview":{"mime":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgMdryHwADEgHqKCEd6wAAAABJRU5ErkJggg=="},"document":{"artboards":[],"layers":[]},"images":{},"profiles":{}}"#;
    const JSON_OLD_NAME: &[u8] = br#"{"format":"drawcraft","version":2,"generator":"VectorCraft test","preview":{"mime":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgMdryHwADEgHqKCEd6wAAAABJRU5ErkJggg=="},"document":{"artboards":[],"layers":[]},"images":{},"profiles":{}}"#;
    const GZIP_RED: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 37, 143, 193, 78, 195, 48, 16, 68, 127, 5, 237, 149, 72, 244, 144, 34, 148, 155, 19, 66, 9, 149, 168, 154, 210, 136,
        10, 113, 216, 166, 182, 177, 136, 237, 202, 113, 90, 80, 148, 127, 103, 55, 248, 96, 207, 120, 158, 180, 179, 35, 40, 31, 44, 70, 200, 224, 34, 219,
        232, 67, 27, 80, 69, 72, 200, 133, 222, 120, 7, 217, 50, 1, 45, 157, 12, 72, 33, 81, 205, 76, 21, 76, 221, 68, 217, 51, 122, 14, 242, 98, 228, 21, 178,
        17, 172, 177, 146, 32, 99, 81, 203, 187, 179, 211, 148, 158, 48, 34, 127, 53, 249, 166, 190, 46, 214, 43, 237, 5, 157, 215, 221, 254, 171, 220, 107,
        150, 21, 95, 121, 33, 14, 244, 60, 46, 42, 119, 187, 22, 179, 234, 202, 109, 83, 167, 110, 181, 73, 171, 123, 245, 243, 156, 234, 163, 200, 95, 132,
        120, 168, 173, 26, 222, 151, 204, 136, 178, 123, 122, 251, 222, 13, 91, 91, 20, 48, 209, 40, 223, 14, 86, 186, 200, 77, 48, 196, 163, 199, 112, 234,
        33, 251, 248, 76, 160, 195, 95, 90, 136, 53, 113, 115, 61, 50, 227, 196, 229, 189, 50, 221, 191, 155, 254, 0, 158, 85, 209, 211, 14, 1, 0, 0,
    ];

    #[test]
    fn vectorcraft_preview_imports_as_a_still_with_alpha() {
        assert!(is_importable(Path::new("Art.vectorcraft")));
        assert!(is_importable(Path::new("Art.drawcraft")));
        let source = open_reader("Art.vectorcraft", Arc::new(MemReader(JSON_RED.into())), &[], &[]).expect("open preview");
        assert_eq!(source.info().kind, MediaKind::Still);
        let video = source.info().video.as_ref().expect("video info");
        assert_eq!((video.width, video.height, video.has_alpha), (2, 1, true));
        let frame = source.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
        assert!(matches!(&frame.data, PixelData::Rgba8(rgba) if rgba.as_slice() == [220, 30, 40, 255, 220, 30, 40, 128]));
    }

    #[test]
    fn compressed_and_old_name_drawcraft_files_open_too() {
        assert!(super::sniff("Art.vectorcraft", &GZIP_RED[..64.min(GZIP_RED.len())]));
        let source = open_reader("Art.vectorcraft", Arc::new(MemReader(GZIP_RED.into())), &[], &[]).expect("gzip vectorcraft");
        let frame = source.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
        assert!(matches!(&frame.data, PixelData::Rgba8(rgba) if rgba.as_slice() == [220, 30, 40, 255, 220, 30, 40, 128]));
        let old = open_reader("Old.drawcraft", Arc::new(MemReader(JSON_OLD_NAME.into())), &[], &[]).expect("drawcraft");
        let frame = old.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
        assert!(matches!(&frame.data, PixelData::Rgba8(rgba) if rgba.as_slice() == [4, 50, 180, 255]));
    }

    #[test]
    fn a_vectorcraft_without_preview_explains_what_to_do() {
        let json = r#"{"format":"vectorcraft","version":5,"document":{"artboards":[],"layers":[]},"images":{},"profiles":{}}"#;
        let error = open_reader("Empty.vectorcraft", Arc::new(MemReader(json.as_bytes().into())), &[], &[]).err().expect("refused");
        assert!(matches!(error, MediaError::Unsupported(ref message) if message.contains("no preview image")), "{error:?}");
    }

    #[test]
    fn changing_the_preview_changes_the_imported_picture() {
        let first = open_reader("Art.vectorcraft", Arc::new(MemReader(JSON_RED.into())), &[], &[]).unwrap();
        let second = open_reader("Art.vectorcraft", Arc::new(MemReader(JSON_GREEN.into())), &[], &[]).unwrap();
        let a = first.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        let b = second.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        let PixelData::Rgba8(a) = &a.data else { panic!("rgba") };
        let PixelData::Rgba8(b) = &b.data else { panic!("rgba") };
        assert_ne!(a.as_slice(), b.as_slice());
        assert_eq!(b.as_slice(), [4, 50, 180, 255]);
    }
}
