use super::*;
use crate::{FrameRequest, MediaError, MediaKind, open_bytes};

#[test]
fn animation_candidates_require_complete_supported_signatures() {
    for (header, format) in
        [(b"\x89PNG\r\n\x1a\n".as_slice(), Format::Apng), (b"GIF87a", Format::Gif), (b"GIF89a", Format::Gif), (b"RIFF\0\0\0\0WEBP", Format::WebP)]
    {
        assert_eq!(Format::sniff(header), Some(format));
        for len in 0..header.len() {
            assert_eq!(Format::sniff(&header[..len]), None);
        }
    }

    assert_eq!(Format::sniff(b"GIF88a"), None);
    assert_eq!(Format::sniff(b"RIFF\0\0\0\0WAVE"), None);
    assert_eq!(Format::sniff(b"\xff\xd8\xff"), None);
}

const W: u32 = 4;
const H: u32 = 2;

/// A 4×2 RGBA picture: the left half `rgb` with alpha `left_alpha`, the right half `rgb` opaque.
fn picture(rgb: [u8; 3], left_alpha: u8) -> Vec<u8> {
    let mut px = Vec::new();
    for _y in 0..H {
        for x in 0..W {
            let a = if x < W / 2 { left_alpha } else { 255 };
            px.extend_from_slice(&[rgb[0], rgb[1], rgb[2], a]);
        }
    }
    px
}

/// An APNG whose frames are `frames` (RGBA, W×H) with delays `(numerator, denominator)` seconds.
fn apng(frames: &[(Vec<u8>, (u16, u16))]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, W, H);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.set_animated(frames.len() as u32, 0).unwrap();
        let mut w = e.write_header().unwrap();
        for (px, (num, den)) in frames {
            w.set_frame_delay(*num, *den).unwrap();
            w.set_dispose_op(png::DisposeOp::None).unwrap();
            w.set_blend_op(png::BlendOp::Source).unwrap();
            w.write_image_data(px).unwrap();
        }
        w.finish().unwrap();
    }
    out
}

/// A GIF whose frames are `frames` (RGBA, W×H) with delays in milliseconds.
fn gif(frames: &[(Vec<u8>, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = image::codecs::gif::GifEncoder::new(&mut out);
        e.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        let frames = frames.iter().map(|(px, ms)| {
            let img = image::RgbaImage::from_raw(W, H, px.clone()).unwrap();
            image::Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(*ms, 1))
        });
        e.encode_frames(frames).unwrap();
    }
    out
}

/// A small animated WebP built from lossless WebP frame bitstreams.
fn webp(frames: &[(Vec<u8>, u32)]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(kind);
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(data);
        if !data.len().is_multiple_of(2) {
            out.push(0);
        }
    }

    fn u24(out: &mut [u8], value: u32) {
        out[0] = value as u8;
        out[1] = (value >> 8) as u8;
        out[2] = (value >> 16) as u8;
    }

    fn frame_chunk(pixels: &[u8], duration_ms: u32) -> Vec<u8> {
        let mut encoded = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut encoded).encode(pixels, W, H, image::ExtendedColorType::Rgba8).unwrap();

        let mut pos = 12;
        let bitstream = loop {
            let header = encoded.get(pos..pos + 8).unwrap();
            let size = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            let end = pos + 8 + size + size % 2;
            if &header[..4] == b"VP8L" {
                break encoded.get(pos..end).unwrap().to_vec();
            }
            pos = end;
        };

        let mut data = vec![0; 16];
        u24(&mut data[6..9], W - 1);
        u24(&mut data[9..12], H - 1);
        u24(&mut data[12..15], duration_ms);
        data[15] = 0x02; // replace the previous canvas instead of blending
        data.extend_from_slice(&bitstream);
        data
    }

    let mut chunks = Vec::new();
    let mut extended = [0; 10];
    extended[0] = 0x12; // alpha and animation flags
    u24(&mut extended[4..7], W - 1);
    u24(&mut extended[7..10], H - 1);
    chunk(&mut chunks, b"VP8X", &extended);
    chunk(&mut chunks, b"ANIM", &[0, 0, 0, 0, 0, 0]);
    for (pixels, duration_ms) in frames {
        chunk(&mut chunks, b"ANMF", &frame_chunk(pixels, *duration_ms));
    }

    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(chunks.len() + 4).unwrap().to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&chunks);
    out
}

/// Convert a whole number of milliseconds to media ticks.
fn ms(n: i64) -> Tick {
    Tick(n * TICKS_PER_SECOND / 1000)
}

/// Read the decoded RGBA pixels shown at a media time.
fn pixels(s: &dyn MediaSource, t: Tick) -> Vec<u8> {
    match &s.video_frame(FrameRequest::full(t)).unwrap().data {
        filmcraft_frame::PixelData::Rgba8(p) => p.to_vec(),
        _ => panic!("not RGBA"),
    }
}

#[test]
fn apng_plays_every_frame_with_its_timing_and_keeps_transparency() {
    let (red, green, blue) = (picture([255, 0, 0], 0), picture([0, 255, 0], 128), picture([0, 0, 255], 255));
    let bytes = apng(&[(red.clone(), (1, 10)), (green.clone(), (1, 5)), (blue.clone(), (1, 10))]);
    let s = open_bytes("spin.png", bytes.into(), &[]).unwrap();
    let info = s.info();
    assert_eq!(info.kind, MediaKind::Movie, "an APNG is a clip, not a still (#402)");
    assert_eq!(info.duration, ms(400));
    let v = info.video.as_ref().unwrap();
    assert_eq!((v.width, v.height, v.codec.as_str()), (W, H, "APNG"));
    assert!(v.has_alpha, "transparent pixels are reported");
    assert_eq!(pixels(&*s, Tick::ZERO), red, "fully transparent pixels keep alpha 0, not black");
    assert_eq!(pixels(&*s, ms(99)), red);
    assert_eq!(pixels(&*s, ms(100)), green);
    assert_eq!(pixels(&*s, ms(299)), green, "the second frame lasts its 200 ms");
    assert_eq!(pixels(&*s, ms(300)), blue);
    assert_eq!(pixels(&*s, ms(10_000)), blue, "past the end: the last frame");
    assert_eq!(pixels(&*s, Tick(-5)), red, "before the start: the first frame");
}

#[test]
fn identical_frames_merge_into_one_longer_frame() {
    let (a, b) = (picture([10, 20, 30], 255), picture([40, 50, 60], 255));
    let bytes = apng(&[(a.clone(), (1, 10)), (a.clone(), (1, 10)), (a, (1, 10)), (b.clone(), (1, 10))]);
    let s = open("hold.png", &bytes).unwrap().unwrap();
    assert_eq!(s.frame_count(), 2);
    assert_eq!(s.frame_start(1), Some(ms(300)));
    assert_eq!(s.info().duration, ms(400));
    assert!(!s.info().video.as_ref().unwrap().has_alpha);
    assert_eq!(s.info().frame_rate(), FrameRate::new(10, 1), "the most common frame length is 100 ms");
    assert_eq!(pixels(&s, ms(350)), b);
}

#[test]
fn animated_gif_plays_every_frame_with_transparency() {
    let (red, green) = (picture([255, 0, 0], 0), picture([0, 255, 0], 255));
    let bytes = gif(&[(red, 40), (green, 0)]);
    let s = open_bytes("wave.gif", bytes.into(), &[]).unwrap();
    let info = s.info();
    assert_eq!(info.kind, MediaKind::Movie);
    assert_eq!(info.video.as_ref().unwrap().codec, "GIF");
    assert_eq!(info.duration, ms(140), "40 ms, then a zero delay played as 100 ms as browsers do");
    assert!(info.video.as_ref().unwrap().has_alpha);
    let first = pixels(&*s, Tick::ZERO);
    assert_eq!(first[3], 0, "the GIF's transparent pixels stay transparent");
    assert_eq!(&first[12..16], &[255, 0, 0, 255]);
    assert_eq!(&pixels(&*s, ms(40))[0..4], &[0, 255, 0, 255]);
}

#[test]
fn animated_webp_plays_every_frame_with_timing_and_transparency() {
    let (red, green) = (picture([255, 0, 0], 128), picture([0, 255, 0], 0));
    let bytes = webp(&[(red.clone(), 40), (green.clone(), 60)]);
    let s = open_bytes("wave.webp", bytes.into(), &[]).unwrap();
    let info = s.info();
    assert_eq!(info.kind, MediaKind::Movie);
    assert_eq!(info.video.as_ref().unwrap().codec, "WebP");
    assert_eq!(info.duration, ms(100));
    assert!(info.video.as_ref().unwrap().has_alpha);
    assert_eq!(pixels(&*s, Tick::ZERO), red);
    assert_eq!(pixels(&*s, ms(39)), red);
    assert_eq!(pixels(&*s, ms(40)), green);
}

/// Sticker and logo animations draw each frame over a canvas cleared of the one before it: every
/// frame blends and is disposed of after its time. Earlier frames must not show through.
#[test]
fn animated_webp_clears_a_disposed_frame() {
    let (red, green) = (picture([255, 0, 0], 255), picture([0, 255, 0], 0));
    let mut bytes = webp(&[(red.clone(), 40), (green.clone(), 60)]);
    let frames: Vec<usize> = bytes.windows(4).enumerate().filter(|(_, w)| w == b"ANMF").map(|(i, _)| i).collect();
    assert_eq!(frames.len(), 2);
    for at in frames {
        bytes[at + 8 + 15] = 0x01; // blend over the canvas; clear the frame's area after its time
    }
    let s = open_bytes("sticker.webp", bytes.into(), &[]).unwrap();
    let second = pixels(&*s, ms(40));
    assert_eq!(second[..8], [0; 8], "the red frame is gone from the transparent half");
    assert_eq!(second[8..16], green[8..16]);
    assert_eq!(pixels(&*s, Tick::ZERO), red, "an opaque frame keeps its exact colour");
}

#[test]
fn identical_webp_frames_remain_a_clip_when_merged() {
    let frame = picture([20, 40, 60], 255);
    let bytes = webp(&[(frame.clone(), 40), (frame, 60)]);
    let decoded = open("hold.webp", &bytes).expect("animated WebP").expect("decodes");
    assert_eq!(decoded.frame_count(), 1, "equal pictures still merge");
    assert_eq!(decoded.info().kind, MediaKind::Movie);
    assert_eq!(decoded.info().duration, ms(100), "merged frames keep their encoded duration");

    let imported = open_bytes("hold.webp", bytes.into(), &[]).unwrap();
    assert_eq!(imported.info().kind, MediaKind::Movie, "the still-image fallback must not discard the duration");
    assert_eq!(imported.info().duration, ms(100));
}

#[test]
fn animated_webp_rejects_an_oversized_canvas_before_decoding_frames() {
    let frame = picture([1, 2, 3], 255);
    let mut bytes = webp(&[(frame.clone(), 40), (frame, 60)]);
    // VP8X canvas width and height are stored as 24-bit values minus one.
    for (offset, dimension) in [(24, 25_000u32), (27, 25_000u32)] {
        let value = (dimension - 1).to_le_bytes();
        bytes[offset..offset + 3].copy_from_slice(&value[..3]);
    }
    assert!(matches!(
        open("large.webp", &bytes),
        Some(Err(MediaError::Unsupported(message))) if message.contains("frame limit")
    ));
}

#[test]
fn single_frame_files_stay_stills() {
    let one_frame_apng = apng(&[(picture([1, 2, 3], 255), (1, 10))]);
    let one_frame_gif = gif(&[(picture([1, 2, 3], 255), 100)]);
    let one_frame_webp = webp(&[(picture([1, 2, 3], 255), 100)]);
    let mut plain = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_raw(W, H, picture([1, 2, 3], 0)).unwrap().write_to(&mut plain, image::ImageFormat::Png).unwrap();
    let mut plain_webp = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut plain_webp).encode(&picture([1, 2, 3], 0), W, H, image::ExtendedColorType::Rgba8).unwrap();
    for (name, bytes) in
        [("one.png", one_frame_apng), ("one.gif", one_frame_gif), ("one.webp", one_frame_webp), ("plain.png", plain.into_inner()), ("plain.webp", plain_webp)]
    {
        assert!(open(name, &bytes).is_none(), "{name}");
        let s = open_bytes(name, bytes.into(), &[]).unwrap();
        assert_eq!(s.info().kind, MediaKind::Still, "{name}");
    }
}

#[test]
fn damaged_files_never_panic() {
    let frames: Vec<_> = (0..6u8).map(|i| (picture([i * 40, 0, 255 - i * 40], i * 40), (1, 10))).collect();
    let png_bytes = apng(&frames);
    let gif_bytes = gif(&frames.iter().map(|(p, _)| (p.clone(), 100)).collect::<Vec<_>>());
    let webp_bytes = webp(&frames.iter().map(|(p, _)| (p.clone(), 100)).collect::<Vec<_>>());
    for whole in [png_bytes, gif_bytes, webp_bytes] {
        for cut in (0..whole.len()).step_by(7) {
            // truncated: opens as fewer frames, a still or an error, never a panic
            let _ = open_bytes("cut", whole[..cut].to_vec().into(), &[]);
        }
        let mut flipped = whole.clone();
        for i in (40..flipped.len()).step_by(11) {
            if let Some(b) = flipped.get_mut(i) {
                *b ^= 0x5A;
            }
        }
        let _ = open_bytes("flipped", flipped.into(), &[]);
    }
}

#[test]
fn a_damaged_later_frame_keeps_the_frames_before_it() {
    let frames: Vec<_> = (0..4u8).map(|i| (picture([i * 60, 1, 2], 255), (1, 10))).collect();
    let whole = apng(&frames);
    // cut inside the last frame's data: the first three frames still play
    let cut = whole.len() - 20;
    let s = open("cut.png", &whole[..cut]).expect("still animated").expect("opens");
    assert_eq!(s.frame_count(), 3);
    assert_eq!(s.info().duration, ms(300));
    assert_eq!(pixels(&s, Tick::ZERO), frames[0].0);
}

#[test]
fn frame_delays_have_browser_minimums_and_never_overflow() {
    let d = |n: u32, den: u32| Delay::from_numer_denom_ms(n, den);
    assert_eq!(Format::Gif.frame_ticks(d(0, 1)), ms(100));
    assert_eq!(Format::Gif.frame_ticks(d(10, 1)), ms(100));
    assert_eq!(Format::Gif.frame_ticks(d(20, 1)), ms(20));
    assert_eq!(Format::Apng.frame_ticks(d(0, 1)), ms(10));
    assert_eq!(Format::Apng.frame_ticks(d(40, 1)), ms(40));
    assert_eq!(Format::Apng.frame_ticks(d(1000, 3)), Tick(TICKS_PER_SECOND / 3));
    assert!(Format::Apng.frame_ticks(d(u32::MAX, 1)).0 > 0);
    assert_eq!(Format::WebP.frame_ticks(d(0, 1)), ms(10));
    assert_eq!(Format::WebP.frame_ticks(d(40, 1)), ms(40));
}

#[test]
fn clip_rate_follows_the_common_frame_length() {
    assert_eq!(rate_of(&[ms(40), ms(40), ms(100)]), FrameRate::new(25, 1));
    assert_eq!(rate_of(&[ms(5_000), ms(5_000)]), FrameRate::FPS_30, "0.2 fps is not a video rate");
    assert_eq!(rate_of(&[]), FrameRate::FPS_30);
}

#[test]
fn repeated_identical_frames_count_once_toward_the_decode_budget() {
    let (a, b, c) = (picture([9, 9, 9], 255), picture([1, 2, 3], 255), picture([4, 5, 6], 255));
    let decode = |frames: &[(Vec<u8>, u32)], budget: usize| {
        let bytes: Arc<[u8]> = Arc::from(gif(frames));
        let mut d = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(&bytes[..])).unwrap();
        d.set_limits(image::Limits::default()).unwrap();
        AnimatedSource::from_frames("a.gif", Format::Gif, bytes.clone(), d.into_frames(), CACHE.clone(), budget)
    };
    // a frame is 32 bytes: many repeats of one picture cost 32, so a long valid animation is not cut
    let long = decode(&[(a.clone(), 100), (a.clone(), 100), (a.clone(), 100), (a.clone(), 100), (b.clone(), 100), (b.clone(), 100)], 70).expect("animation");
    assert_eq!(long.frame_count(), 2);
    assert_eq!(long.info().duration, ms(600));
    // only identical frames and a tight budget: still a still image, nothing was lost
    assert!(decode(&[(a.clone(), 100), (a.clone(), 100), (a.clone(), 100)], 70).is_none());
    // distinct pictures past the budget still end the clip there
    let cut = decode(&[(a, 100), (b, 100), (c, 100)], 70).expect("the truncated animation is kept");
    assert_eq!(cut.frame_count(), 2);
}

/// #2474: animated image sources share a bounded cache; frames past the budget are evicted and
/// decoded again on demand from the file, and dropping the source frees all its frames from the cache.
#[test]
fn animated_sources_share_a_bounded_cache_and_decode_again_after_eviction() {
    let frame_bytes = (W * H * 4) as usize;
    // Budget fits 2 frames (64 bytes); 3rd frame will trigger eviction
    let cache = Arc::new(FrameCache::new(frame_bytes * 2 + frame_bytes / 2));

    let f0 = picture([10, 20, 30], 255);
    let f1 = picture([40, 50, 60], 255);
    let f2 = picture([70, 80, 90], 255);

    let bytes = Arc::from(apng(&[(f0.clone(), (1, 10)), (f1.clone(), (1, 10)), (f2.clone(), (1, 10))]));
    let s = from_bytes_with_cache("bounded.png", bytes, cache.clone()).expect("animated").expect("opens");

    assert_eq!(s.frame_count(), 3);
    // At open, 3 frames were inserted; eviction target brought cache down to 2 frames
    // So frame 0 was evicted, frames 1 and 2 remain cached
    assert!(!s.is_cached(0), "frame 0 evicted under memory budget");
    assert!(s.is_cached(1) && s.is_cached(2));

    // Requesting evicted frame 0 decodes again on demand
    assert_eq!(pixels(&s, Tick::ZERO), f0);
    assert!(s.is_cached(0), "frame 0 recached on demand");

    // Dropping the source removes all its entries from the cache
    drop(s);
    assert_eq!(cache.bytes(), 0, "dropped source frees its frames from the cache");
}

#[test]
fn animated_frame_cache_decodes_later_merged_frame_and_recaches_intermediate() {
    let frame_bytes = (W * H * 4) as usize;
    let cache = Arc::new(FrameCache::new(frame_bytes * 4));

    let (a, b, c) = (picture([10, 20, 30], 255), picture([40, 50, 60], 255), picture([70, 80, 90], 255));
    // raw frames: A, A, B, C -> 3 merged logical frames (0: A, 1: B, 2: C) with raw_indices [0, 2, 3]
    let bytes = Arc::from(apng(&[(a.clone(), (1, 10)), (a.clone(), (1, 10)), (b.clone(), (1, 10)), (c.clone(), (1, 10))]));
    let s = from_bytes_with_cache("merged_bounded.png", bytes, cache.clone()).expect("animated").expect("opens");
    assert_eq!(s.frame_count(), 3);

    // Explicitly evict frames 1 and 2 so requesting frame 2 exercises raw_indices lookup and intermediate-frame insertion
    cache.remove(&(s.id(), 1));
    cache.remove(&(s.id(), 2));
    assert!(s.is_cached(0));
    assert!(!s.is_cached(1));
    assert!(!s.is_cached(2));

    // Requesting frame 2 (target_idx > 0) decodes raw stream, inserts intermediate frame 1, and returns frame 2
    assert_eq!(pixels(&s, ms(300)), c);
    assert!(s.is_cached(2), "final frame 2 recached on demand");
    assert!(s.is_cached(1), "intermediate merged frame 1 recached during decode");

    drop(s);
    assert_eq!(cache.bytes(), 0);
}
