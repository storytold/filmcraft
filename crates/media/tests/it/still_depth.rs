//! Stills and image-sequence frames that store more than 8 bits per channel keep them.
use std::sync::Arc;

use filmcraft_frame::PixelData;
use filmcraft_media::sequence::{FrameLoader, ImageSequenceSource};
use filmcraft_media::{FrameRequest, MediaSource, open_bytes};
use filmcraft_time::{FrameRate, Tick};
use image::{DynamicImage, ImageBuffer, ImageFormat, Luma, Rgb, Rgba};

const W: u32 = 1024;

/// One code per column, from black to white.
fn code(x: u32) -> u16 {
    (x * 65_535 / (W - 1)) as u16
}

fn encoded(img: DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn rgb16() -> DynamicImage {
    DynamicImage::ImageRgb16(ImageBuffer::from_fn(W, 2, |x, _| Rgb([code(x); 3])))
}

fn dpx10() -> Vec<u8> {
    let codes: Vec<u16> = (0..2).flat_map(|_| (0..W).flat_map(|x| [x as u16; 3])).collect();
    let pic = craft_dpx::Picture { width: W, height: 2, layout: craft_dpx::Layout::Rgb, bits: 10, codes: &codes };
    craft_dpx::encode(&pic, &craft_dpx::Metadata::default()).unwrap()
}

/// Distinct values of the green channel, as the compositor gets it.
fn levels(src: &dyn MediaSource) -> usize {
    let f = src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
    let mut green: Vec<u32> = f.to_linear_f32().as_chunks::<4>().0.iter().map(|p| p[1].to_bits()).collect();
    green.sort_unstable();
    green.dedup();
    green.len()
}

/// An 8-bit stage leaves at most 256 of the 1024 levels.
#[test]
fn stills_above_8_bit_keep_their_levels() {
    let cases = [
        ("rgb.png", encoded(rgb16(), ImageFormat::Png), "RGB 16-bit"),
        (
            "rgba.png",
            encoded(DynamicImage::ImageRgba16(ImageBuffer::from_fn(W, 2, |x, _| Rgba([code(x), code(x), code(x), 65_535]))), ImageFormat::Png),
            "RGBA 16-bit",
        ),
        ("grey.png", encoded(DynamicImage::ImageLuma16(ImageBuffer::from_fn(W, 2, |x, _| Luma([code(x)]))), ImageFormat::Png), "RGB 16-bit"),
        ("rgb.tif", encoded(rgb16(), ImageFormat::Tiff), "RGB 16-bit"),
        ("rgb.dpx", dpx10(), "RGB 16-bit"),
    ];
    for (name, bytes, pixel_format) in cases {
        let src = open_bytes(name, bytes.into(), &[]).unwrap();
        assert_eq!(src.info().video.as_ref().unwrap().pixel_format, pixel_format, "{name}");
        assert_eq!(levels(src.as_ref()), W as usize, "{name}");
    }
}

/// Every frame of a sequence, not only the first one, which is decoded when it is opened. The second
/// frame runs from white to black, so the first one shown in its place is noticed.
#[test]
fn image_sequences_above_8_bit_keep_their_levels() {
    let (first, second) = (encoded(rgb16(), ImageFormat::Png), encoded(rgb16().fliph(), ImageFormat::Png));
    let loader: FrameLoader = Arc::new(move |path: &str| Ok(if path == "a1.png" { first.clone() } else { second.clone() }));
    let s = ImageSequenceSource::new("a1.png", vec![Some("a1.png".into()), Some("a2.png".into())], FrameRate::FPS_24, loader).unwrap();
    assert_eq!(s.info().video.as_ref().unwrap().pixel_format, "RGB 16-bit");
    assert_eq!(levels(&s), W as usize);
    let second = s.video_frame(FrameRequest::full(FrameRate::FPS_24.tick_of(1))).unwrap();
    let PixelData::Rgba16(px) = &second.data else { panic!("{}", second.format_label()) };
    let green: Vec<u16> = px.as_chunks::<4>().0.iter().take(W as usize).map(|p| p[1]).collect();
    assert_eq!(green, (0..W).rev().map(code).collect::<Vec<_>>());
}

#[test]
fn eight_bit_stills_stay_8_bit() {
    let src = open_bytes("a.png", encoded(DynamicImage::ImageRgb8(rgb16().into_rgb8()), ImageFormat::Png).into(), &[]).unwrap();
    assert_eq!(src.info().video.as_ref().unwrap().pixel_format, "RGB 8-bit");
    assert!(matches!(src.video_frame(FrameRequest::full(Tick::ZERO)).unwrap().data, PixelData::Rgba8(_)));
}
