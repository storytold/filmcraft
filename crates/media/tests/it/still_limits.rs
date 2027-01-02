//! Still allocation and pixel-cap limits: headers declaring more than `MAX_PIXELS` are refused
//! before allocating pixels, while valid large 16-bit TIFFs within `MAX_PIXELS` still decode past
//! the image crate's default 512 MiB allowance.

use std::sync::Arc;

use filmcraft_frame::PixelData;
use filmcraft_media::still::{decode_raster, probe_geometry};
use filmcraft_media::{FrameRequest, MediaError, MediaKind, open_bytes};
use filmcraft_time::Tick;

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend((body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend(kind);
    out.extend(body);
    let crc = crc32(&out[start..]);
    out.extend(crc.to_be_bytes());
}

/// An 8-bit grayscale PNG header of `w` x `h` followed by an empty IDAT.
fn png_header(w: u32, h: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &[]);
    out
}

/// Minimal little-endian baseline TIFF 6.0 with 16-bit uncompressed RGB strips.
///
/// Every strip's `StripOffsets` points at `strip_data`, so multi-strip large-image tests reuse one
/// strip payload instead of holding hundreds of megabytes of duplicate input bytes.
fn rgb16_tiff(width: u32, height: u32, rows_per_strip: u32, strip_byte_counts: Vec<u32>, strip_data: &[u8]) -> Vec<u8> {
    let strips = strip_byte_counts.len();
    let mut entries: Vec<(u16, u16, Vec<u32>)> = vec![
        (256, 4, vec![width]),          // ImageWidth
        (257, 4, vec![height]),         // ImageLength
        (258, 3, vec![16, 16, 16]),     // BitsPerSample
        (259, 3, vec![1]),              // Compression = None
        (262, 3, vec![2]),              // PhotometricInterpretation = RGB
        (273, 4, vec![0; strips]),      // StripOffsets (patched below)
        (277, 3, vec![3]),              // SamplesPerPixel
        (278, 4, vec![rows_per_strip]), // RowsPerStrip
        (279, 4, strip_byte_counts),    // StripByteCounts
    ];
    entries.sort_by_key(|e| e.0);

    let ifd_at = 8u32;
    let ifd_len = 2 + 12 * entries.len() as u32 + 4;
    let mut extra_data = Vec::new();
    let mut values_at = ifd_at + ifd_len;
    // Place out-of-line tag values right after the IFD, then the pixel strip data at the end.
    let mut encoded: Vec<(u16, u16, u32, Vec<u8>)> = Vec::with_capacity(entries.len());
    for (tag, ty, vals) in &entries {
        let mut bytes = Vec::new();
        for v in vals {
            match ty {
                3 => bytes.extend((*v as u16).to_le_bytes()),
                _ => bytes.extend(v.to_le_bytes()),
            }
        }
        if bytes.len() > 4 {
            values_at += bytes.len() as u32;
        }
        encoded.push((*tag, *ty, vals.len() as u32, bytes));
    }
    let data_at = values_at;

    let mut ifd = (encoded.len() as u16).to_le_bytes().to_vec();
    let mut next_extra = ifd_at + ifd_len;
    for (tag, ty, count, mut bytes) in encoded {
        if tag == 273 {
            bytes.clear();
            for _ in 0..count {
                bytes.extend(data_at.to_le_bytes());
            }
        }
        ifd.extend(tag.to_le_bytes());
        ifd.extend(ty.to_le_bytes());
        ifd.extend(count.to_le_bytes());
        if bytes.len() <= 4 {
            bytes.resize(4, 0);
            ifd.extend(&bytes);
        } else {
            ifd.extend(next_extra.to_le_bytes());
            next_extra += bytes.len() as u32;
            extra_data.extend(bytes);
        }
    }
    ifd.extend(0u32.to_le_bytes());

    let mut out = Vec::with_capacity(data_at as usize + strip_data.len());
    out.extend(b"II*\0");
    out.extend(ifd_at.to_le_bytes());
    out.extend(ifd);
    out.extend(extra_data);
    out.extend(strip_data);
    out
}

fn solid_rgb16_strip(width: u32, rows: u32, rgb: [u16; 3]) -> Vec<u8> {
    let pixel =
        [rgb[0].to_le_bytes()[0], rgb[0].to_le_bytes()[1], rgb[1].to_le_bytes()[0], rgb[1].to_le_bytes()[1], rgb[2].to_le_bytes()[0], rgb[2].to_le_bytes()[1]];
    let pixels = width as usize * rows as usize;
    let mut buf = Vec::with_capacity(pixels * 6);
    for _ in 0..pixels {
        buf.extend_from_slice(&pixel);
    }
    buf
}

#[test]
fn a_picture_over_the_pixel_cap_is_refused_from_its_header() {
    // 2^28 + 1 pixels: its RGBA copy alone would be over 1 GiB
    let e = decode_raster("big.png", &png_header(1 << 14, (1 << 14) + 1)).err().expect("refused").to_string();
    assert!(e.contains("too large"), "{e}");
}

#[test]
fn large_16bit_rgb_tiff_decodes_past_the_default_allocation_cap() {
    // Reproducing #7646 requires crossing image::Limits::default()'s 512 MiB cap, where
    // 2 * decoded + largest strip > 512 MiB (~44.7 MP multi-strip, ~29.8 MP single-strip).
    // Multi-strip 8000 x 5600 (44.8 MP, 21 rows/strip, shared strip payload) via open_bytes:
    let (w, h, rps) = (8000u32, 5600u32, 21u32);
    let strip = solid_rgb16_strip(w, rps, [0x8080, 0x4040, 0xC0C0]);
    let mut counts = Vec::new();
    let mut rem = h;
    while rem > 0 {
        let rows = rem.min(rps);
        counts.push(w * rows * 6);
        rem -= rows;
    }
    let multi = rgb16_tiff(w, h, rps, counts, &strip);
    assert_eq!(probe_geometry("photo.tif", &multi).map(|(pw, ph, _)| (pw, ph)), Some((w, h)));
    let src = open_bytes("photo.tif", Arc::from(multi), &[]).expect("44.8 MP multi-strip 16-bit TIFF imports");
    assert_eq!(src.info().kind, MediaKind::Still);
    let video = src.info().video.as_ref().expect("video stream");
    assert_eq!((video.width, video.height), (w, h));
    let frame = src.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
    let PixelData::Rgba8(rgba) = &frame.data else { panic!("expected RGBA8 still") };
    assert_eq!(&rgba[..4], &[0x80, 0x40, 0xC0, 0xFF]);
    assert_eq!(&rgba[rgba.len() - 4..], &[0x80, 0x40, 0xC0, 0xFF]);
    drop(frame);
    drop(src);

    // Single-strip 8000 x 5600 (44.8 MP): both buffer (256.35 MiB) and single strip (256.35 MiB)
    // together exceed 512 MiB, exercising both avoiding double-deduction and raising max_alloc.
    let single_strip = solid_rgb16_strip(w, h, [0xC0C0, 0x2020, 0x6060]);
    let single = rgb16_tiff(w, h, h, vec![single_strip.len() as u32], &single_strip);
    let r = decode_raster("single.tif", &single).expect("44.8 MP single-strip 16-bit TIFF decodes");
    assert_eq!((r.width, r.height, r.has_alpha), (w, h, false));
    assert_eq!(&r.rgba[..4], &[0xC0, 0x20, 0x60, 0xFF]);
}

#[test]
fn hostile_tiff_pixel_cap_and_oversized_strip_are_refused() {
    // 2^28 + 1 pixels declared in header: refused before allocating any pixel buffer.
    let over_h = (1 << 14) + 1;
    let over_cap = rgb16_tiff(1 << 14, over_h, over_h, vec![0], &[]);
    let err = decode_raster("over.tif", &over_cap).err().expect("refused");
    assert!(matches!(err, MediaError::Unsupported(ref msg) if msg.contains("too large")), "{err}");

    // Tiny file claiming a 4 GiB strip byte count: refused by decoder limits, not allocated.
    let bad_strip = rgb16_tiff(16, 16, 16, vec![u32::MAX], &[0; 16]);
    let err = decode_raster("bad_strip.tif", &bad_strip).err().expect("refused");
    assert!(matches!(err, MediaError::Decode(ref msg) if msg.contains("Memory limit exceeded")), "{err}");
}
