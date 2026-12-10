use super::*;
use filmcraft_isobmff::{Brand, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_media::FrameRequest;

/// A one-frame 64×32 ProRes MOV (bright left half, dark right half) whose `tkhd` matrix is
/// replaced by `matrix` — built here, no media files.
fn rotated_mov(matrix: [i32; 9]) -> Arc<[u8]> {
    let (w, h) = (64u32, 32u32);
    let mut fr = craft_video::prores::Frame::new(w, h, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
    for (i, y) in fr.y.iter_mut().enumerate() {
        *y = if (i as u32 % w) < w / 2 { 800 } else { 100 };
    }
    let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, w, h).encode(&fr).expect("encode");
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let t = mux.add_track(TrackConfig::new(SampleEntry::prores(FourCc(*b"apch"), w as u16, h as u16), 25)).expect("track");
    mux.write_sample(t, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    let mut b = mux.finish().expect("finish").into_inner();
    // tkhd (ISO/IEC 14496-12 §8.3.2): version/flags, then 20 (v0) or 32 (v1) bytes of
    // times/id/duration, 8 reserved, layer, alternate_group, volume, reserved, matrix
    let k = b.windows(4).position(|x| x == b"tkhd").expect("tkhd") + 4;
    let m = k + 4 + if b[k] == 1 { 32 } else { 20 } + 16;
    for (j, v) in matrix.iter().enumerate() {
        b[m + j * 4..m + j * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    b.into()
}

/// A four-frame 25 fps ProRes MOV (64×32) whose video track carries `edits`.
fn mov_with_edits(edits: Vec<filmcraft_isobmff::Edit>) -> Arc<[u8]> {
    mov_at(25, 1000, 4, edits)
}

/// An `n`-frame ProRes MOV (64×32) at `fps` (track timescale `fps`, one tick per frame) with movie
/// timescale `movie`, whose video track carries `edits`.
fn mov_at(fps: u32, movie: u32, n: usize, edits: Vec<filmcraft_isobmff::Edit>) -> Arc<[u8]> {
    let fr = craft_video::prores::Frame::new(64, 32, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
    let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, 64, 32).encode(&fr).expect("encode");
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions { movie_timescale: movie, ..WriterOptions::new(Brand::Mov) }).expect("writer");
    let mut cfg = TrackConfig::new(SampleEntry::prores(FourCc(*b"apch"), 64, 32), fps);
    cfg.edits = edits;
    let t = mux.add_track(cfg).expect("track");
    for _ in 0..n {
        mux.write_sample(t, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    }
    mux.finish().expect("finish").into_inner().into()
}

/// A clip lasts as long as its edit list presents it, not as long as its media (`mdhd`) runs.
/// Every ffmpeg / x264 MP4 with B-frames skips its reorder delay with an edit and imported one
/// frame too long; a video track delayed by an empty edit lost its last frame.
#[test]
fn duration_follows_the_edit_list() {
    use filmcraft_isobmff::Edit;
    let frames = |s: &Mp4Source| s.info().duration.to_rational_floor(1, 25);
    // no edit list: the media duration
    assert_eq!(frames(&Mp4Source::open("plain.mov", mov_with_edits(Vec::new())).expect("open")), 4);
    // skip the first frame (B-frame delay style): three frames play (movie timescale 1000 ms)
    let skip = vec![Edit { segment_duration: 120, media_time: 1, media_rate: 0x10000 }];
    assert_eq!(frames(&Mp4Source::open("skip.mov", mov_with_edits(skip)).expect("open")), 3);
    // a one-frame empty edit, then all four frames: five frames, and the last one is there
    let delayed = vec![Edit { segment_duration: 40, media_time: -1, media_rate: 0x10000 }, Edit { segment_duration: 160, media_time: 0, media_rate: 0x10000 }];
    let s = Mp4Source::open("delayed.mov", mov_with_edits(delayed)).expect("open");
    // the edit list spans five frames, but the presentation is rebased to the first picture,
    // so four frames play and the last one is there (review on #1289)
    assert_eq!(frames(&s), 4);
    assert!(s.video_frame(FrameRequest::full(Tick::from_rational(3, 1, 25))).is_ok());
    // hostile segment durations fall back to the media duration instead of wrapping
    let huge = vec![Edit { segment_duration: u64::MAX, media_time: 0, media_rate: 0x10000 }];
    assert_eq!(frames(&Mp4Source::open("huge.mov", mov_with_edits(huge)).expect("open")), 4);
    let zero = vec![Edit { segment_duration: 0, media_time: 0, media_rate: 0x10000 }];
    assert_eq!(frames(&Mp4Source::open("zero.mov", mov_with_edits(zero)).expect("open")), 4);
}

/// Edit durations are whole milliseconds (the movie timescale ffmpeg, x264 and our own exports
/// write), so a clip whose length is not a whole number of milliseconds lost its last frame: 320
/// frames at 24 fps (13.3333 s, written as 13 333) imported as 319.
#[test]
fn an_edit_rounded_to_the_movie_timescale_keeps_the_last_frame() {
    use filmcraft_isobmff::Edit;
    let frames = |s: &Mp4Source| s.info().duration.to_rational_floor(1, 24);
    let open = |n: usize, edits: Vec<Edit>| Mp4Source::open("rounded.mov", mov_at(24, 1000, n, edits)).expect("open");
    // the whole media: 5 frames = 208.33 ms, written as 208
    let whole = vec![Edit { segment_duration: 208, media_time: 0, media_rate: 0x10000 }];
    let s = open(5, whole);
    assert_eq!(frames(&s), 5);
    assert_eq!(s.info().duration, Tick::from_rational(5, 1, 24), "exactly the media's length");
    assert!(s.video_frame(FrameRequest::full(Tick::from_rational(4, 1, 24))).is_ok());
    // skip the first frame (B-frame delay style): 4 frames = 166.67 ms, written as 166 (or 167)
    for ms in [166, 167] {
        let skip = vec![Edit { segment_duration: ms, media_time: 1, media_rate: 0x10000 }];
        assert_eq!(frames(&open(5, skip)), 4, "{ms} ms");
    }
    // 320 frames, skipping one: the case from the VA-API long-GOP export
    let long = vec![Edit { segment_duration: 13_291, media_time: 1, media_rate: 0x10000 }];
    assert_eq!(frames(&open(320, long)), 319);
    let long = vec![Edit { segment_duration: 13_333, media_time: 0, media_rate: 0x10000 }];
    assert_eq!(frames(&open(320, long)), 320);
    // an edit that ends a frame or more before the media does still trims it
    let trimmed = vec![Edit { segment_duration: 125, media_time: 0, media_rate: 0x10000 }];
    assert_eq!(frames(&open(5, trimmed)), 3);
    // with the movie timescale the track's (24), nothing is rounded: an edit exactly one unit
    // (one frame) short of the media is a real trim and keeps its four frames
    let one_short = vec![Edit { segment_duration: 4, media_time: 0, media_rate: 0x10000 }];
    let s = Mp4Source::open("one_short.mov", mov_at(24, 24, 5, one_short)).expect("open");
    assert_eq!(s.info().duration, Tick::from_rational(4, 1, 24));
    let whole = vec![Edit { segment_duration: 5, media_time: 0, media_rate: 0x10000 }];
    assert_eq!(frames(&Mp4Source::open("whole24.mov", mov_at(24, 24, 5, whole)).expect("open")), 5);
    // the same at 23 / 23, where the two lengths in Ticks are floored and come out less than a
    // movie unit apart: the comparison is exact, in the timescales themselves
    let one_short = vec![Edit { segment_duration: 4, media_time: 0, media_rate: 0x10000 }];
    let s = Mp4Source::open("one_short23.mov", mov_at(23, 23, 5, one_short)).expect("open");
    assert_eq!(s.info().duration, Tick::from_rational(4, 1, 23));
    // a movie unit (1/24 s) longer than a picture (1/30 s): 4/24 s is exactly five of six pictures,
    // less than a movie unit short of the media but a whole picture short, so a real trim
    let five = vec![Edit { segment_duration: 4, media_time: 0, media_rate: 0x10000 }];
    let s = Mp4Source::open("coarse.mov", mov_at(30, 24, 6, five)).expect("open");
    assert_eq!(s.info().duration, Tick::from_rational(5, 1, 30));
    // a coarse unit still rounds: six pictures (6/30 s = 4.8/24) written rounded up as 5 are less
    // than a unit and less than a picture over the media, so all six play
    let six = vec![Edit { segment_duration: 5, media_time: 0, media_rate: 0x10000 }];
    let s = Mp4Source::open("coarse6.mov", mov_at(30, 24, 6, six)).expect("open");
    assert_eq!(s.info().duration, Tick::from_rational(6, 1, 30));
    // a dwell (rate 0) or a media_time past the end keeps the edit's own length
    let dwell = vec![Edit { segment_duration: 208, media_time: 0, media_rate: 0 }];
    assert_eq!(frames(&open(5, dwell)), 4);
    let past = vec![Edit { segment_duration: 208, media_time: 99, media_rate: 0x10000 }];
    assert_eq!(frames(&open(5, past)), 4);
}

/// A file cut short before the part its edit list plays (a stream copy that starts at a later
/// point, cut early) holds nothing to play. It opened as a clip of no length, placed like a still
/// (review on #5818), or of the sliver the picture before that part runs into it; it fails to open
/// now. Cut after that point, it opens with what it holds.
#[test]
fn a_file_cut_before_the_part_it_plays_fails_to_open() {
    use filmcraft_isobmff::Edit;
    // eight frames at 25 fps (two ticks each), the edit list playing from the middle of the third
    // (movie timescale 1000 ms)
    let fr = craft_video::prores::Frame::new(64, 32, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
    let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, 64, 32).encode(&fr).expect("encode");
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let mut cfg = TrackConfig::new(SampleEntry::prores(FourCc(*b"apch"), 64, 32), 50);
    cfg.edits = vec![Edit { segment_duration: 220, media_time: 5, media_rate: 0x10000 }];
    let t = mux.add_track(cfg).expect("track");
    for _ in 0..8 {
        mux.write_sample(t, WriteSample { data: &data, duration: 2, composition_offset: 0, is_sync: true }).expect("sample");
    }
    let whole: Vec<u8> = mux.finish_faststart().expect("finish").into_inner();
    let start = |k: usize| Mp4Source::open("whole.mov", whole.clone().into()).expect("open").file.tracks[0].samples[k].offset as usize;
    // cut inside the third frame, the two frames it holds end before the part played; inside the
    // fourth, the third runs half a frame into it
    for k in [2, 3] {
        let err = Mp4Source::open("cut.mov", whole[..start(k) + 1].to_vec().into()).err().expect("a file cut before the part it plays fails to open");
        assert!(err.to_string().contains("cut short"), "cut inside frame {k}: {err}");
    }
    // cut inside the fifth frame: the fourth plays
    let s = Mp4Source::open("cut.mov", whole[..start(4) + 1].to_vec().into()).expect("open");
    assert!(s.info().duration > Tick::ZERO);
}

/// #714: a video track without an edit list whose pictures carry a composition delay (B-frame
/// style, as x264 writes them with no `elst`) starts at its first picture. Media time zero
/// repeated picture 0 for the length of the delay and the last pictures never showed.
#[test]
fn unedited_composition_delay_starts_at_the_first_picture() {
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let t = mux.add_track(TrackConfig::new(SampleEntry::prores(FourCc(*b"apch"), 64, 32), 25)).expect("track");
    for k in 0..4u16 {
        let mut fr = craft_video::prores::Frame::new(64, 32, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
        fr.y.fill(100 + 200 * k);
        let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, 64, 32).encode(&fr).expect("encode");
        mux.write_sample(t, WriteSample { data: &data, duration: 1, composition_offset: 2, is_sync: true }).expect("sample");
    }
    let src = Mp4Source::open("delay.mov", mux.finish().expect("finish").into_inner().into()).expect("open");
    assert_eq!(src.info().duration, Tick::from_rational(4, 1, 25));
    let luma = |k: i64| {
        let f = src.video_frame(FrameRequest::full(Tick::from_rational(k, 1, 25))).expect("frame");
        let l = f.luma8();
        l.iter().map(|&v| u32::from(v)).sum::<u32>() / l.len().max(1) as u32
    };
    let seen: Vec<u32> = (0..4).map(luma).collect();
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "one picture per frame, in order: {seen:?}");
}

/// Overwrite the big-endian u32 `skip` bytes after the first `fourcc` box type.
fn patch_u32(b: &mut [u8], fourcc: &[u8; 4], skip: usize, v: u32) {
    let k = b.windows(4).position(|x| x == fourcc).expect("box") + 4 + skip;
    b[k..k + 4].copy_from_slice(&v.to_be_bytes());
}

/// Damaged MOVs found by mutation fuzzing panicked on import: a track with timescale 0
/// ("attempt to divide by zero" in the duration) and one whose sample description list is
/// empty ("index out of bounds" on `entries[0]`). Both must open as an error, or as media
/// that answers requests without panicking.
#[test]
fn damaged_track_headers_never_panic() {
    let identity = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
    // mdhd v0: version/flags, creation, modification, then timescale
    let mut zero_timescale = rotated_mov(identity).to_vec();
    patch_u32(&mut zero_timescale, b"mdhd", 12, 0);
    // stsd: version/flags, then entry_count
    let mut no_entries = rotated_mov(identity).to_vec();
    patch_u32(&mut no_entries, b"stsd", 4, 0);
    for (name, b) in [("ts0.mov", zero_timescale), ("stsd0.mov", no_entries)] {
        if let Ok(s) = Mp4Source::open(name, b.into()) {
            let _ = s.video_frame(FrameRequest::full(Tick::ZERO));
            let _ = s.audio(0, 1024, 48_000);
        }
    }
}

/// Mean luma of the top and bottom halves of the decoded frame, and its size.
fn halves(src: &Mp4Source) -> (u32, u32, u8, u8) {
    let f = src.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
    let l = f.luma8();
    let half = l.len() / 2;
    let mean = |s: &[u8]| (s.iter().map(|&v| v as u32).sum::<u32>() / s.len() as u32) as u8;
    (f.width, f.height, mean(&l[..half]), mean(&l[half..]))
}

#[test]
fn display_matrix_rotates_frames_and_reported_size() {
    const ONE: i32 = 0x10000;
    const W: i32 = 0x4000_0000;
    // identity: landscape 64x32, top and bottom alike
    let s = Mp4Source::open("id.mov", rotated_mov([ONE, 0, 0, 0, ONE, 0, 0, 0, W])).expect("open");
    let v = s.info().video.as_ref().expect("video");
    assert_eq!((v.width, v.height), (64, 32));
    let (w, h, top, bottom) = halves(&s);
    assert_eq!((w, h), (64, 32));
    assert!(top.abs_diff(bottom) < 4);

    // 90° clockwise (what an iPhone writes for portrait): the left half ends up on top
    let s = Mp4Source::open("cw.mov", rotated_mov([0, ONE, 0, -ONE, 0, 0, 32 * ONE, 0, W])).expect("open");
    let v = s.info().video.as_ref().expect("video");
    assert_eq!((v.width, v.height), (32, 64));
    let (w, h, top, bottom) = halves(&s);
    assert_eq!((w, h), (32, 64));
    assert!(top > bottom + 100, "top {top} bottom {bottom}");

    // 270° clockwise: the left half ends up at the bottom
    let s = Mp4Source::open("ccw.mov", rotated_mov([0, -ONE, 0, ONE, 0, 0, 0, 64 * ONE, W])).expect("open");
    let (w, h, top, bottom) = halves(&s);
    assert_eq!((w, h), (32, 64));
    assert!(bottom > top + 100, "top {top} bottom {bottom}");

    // 180°: still landscape
    let s = Mp4Source::open("180.mov", rotated_mov([-ONE, 0, 0, 0, -ONE, 0, 64 * ONE, 32 * ONE, W])).expect("open");
    assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((64, 32)));
}

/// A one-frame 25 fps ProRes MOV (64×32, left half bright) with clean aperture `clap`.
fn clap_mov(clap: filmcraft_isobmff::CleanAperture) -> Arc<[u8]> {
    let (w, h) = (64u32, 32u32);
    let mut fr = craft_video::prores::Frame::new(w, h, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
    for (i, y) in fr.y.iter_mut().enumerate() {
        *y = if (i as u32 % w) < w / 2 { 800 } else { 100 };
    }
    let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, w, h).encode(&fr).expect("encode");
    let mut entry = SampleEntry::prores(FourCc(*b"apch"), w as u16, h as u16);
    entry.video.as_mut().expect("video").clean_aperture = Some(clap);
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let t = mux.add_track(TrackConfig::new(entry, 25)).expect("track");
    mux.write_sample(t, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    mux.finish().expect("finish").into_inner().into()
}

#[test]
fn clean_aperture_crops_frames_and_reported_size() {
    use filmcraft_isobmff::CleanAperture;
    let clap = |w: (u32, u32), h: (u32, u32), dx: (i32, u32), dy: (i32, u32)| CleanAperture { width: w, height: h, horiz_offset: dx, vert_offset: dy };
    // 32x16 moved 8 left of centre: columns 8..40 (24 bright, then 8 dark), rows 8..24
    let s = Mp4Source::open("clap.mov", clap_mov(clap((32, 1), (16, 1), (-8, 1), (0, 1)))).expect("open");
    assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((32, 16)));
    let f = s.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
    assert_eq!((f.width, f.height), (32, 16));
    let l = f.luma8();
    let col = |x: usize| (0..16).map(|y| u32::from(l[y * 32 + x])).sum::<u32>() / 16;
    assert!(col(0) > col(31) + 100 && col(23) > col(24) + 100, "bright up to column 23: {} {} {} {}", col(0), col(23), col(24), col(31));

    // rational sizes and offsets (64/2 = 32): the same rectangle
    let s = Mp4Source::open("clap2.mov", clap_mov(clap((64, 2), (48, 3), (-16, 2), (0, 7)))).expect("open");
    assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((32, 16)));

    // a clean aperture that makes no sense is ignored (the whole picture), never a panic
    for c in [
        clap((0, 1), (16, 1), (0, 1), (0, 1)),
        clap((32, 0), (16, 1), (0, 1), (0, 1)),
        clap((32, 1), (16, 1), (0, 0), (0, 1)),
        clap((65, 1), (16, 1), (0, 1), (0, 1)),
        clap((32, 1), (33, 1), (0, 1), (0, 1)),
        clap((32, 1), (16, 1), (17, 1), (0, 1)),
        clap((32, 1), (16, 1), (0, 1), (-9, 1)),
        clap((32, 1), (16, 1), (i32::MIN, 1), (i32::MAX, 1)),
        clap((u32::MAX, 1), (u32::MAX, 1), (0, 1), (0, 1)),
        clap((1, u32::MAX), (16, 1), (0, u32::MAX), (0, 1)),
        clap((64, 1), (32, 1), (0, 1), (0, 1)),
    ] {
        let s = Mp4Source::open("bad.mov", clap_mov(c)).expect("open");
        assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((64, 32)), "{c:?}");
        let f = s.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
        assert_eq!((f.width, f.height), (64, 32), "{c:?}");
    }
}

#[test]
fn mirrored_or_scaled_matrices_are_not_mistaken_for_rotations() {
    const ONE: i32 = 0x10000;
    const W: i32 = 0x4000_0000;
    // horizontal mirror: not a pure rotation, so the frame is left as stored
    let s = Mp4Source::open("mirror.mov", rotated_mov([-ONE, 0, 0, 0, ONE, 0, 64 * ONE, 0, W])).expect("open");
    let (w, h, top, bottom) = halves(&s);
    assert_eq!((w, h), (64, 32));
    assert!(top.abs_diff(bottom) < 4);
    // a 2× scaled identity is still upright (only the signs decide the rotation)
    let s = Mp4Source::open("scaled.mov", rotated_mov([2 * ONE, 0, 0, 0, 2 * ONE, 0, 0, 0, W])).expect("open");
    assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((64, 32)));
    // a scaled quarter turn is still a quarter turn
    let s = Mp4Source::open("cw2.mov", rotated_mov([0, 2 * ONE, 0, -2 * ONE, 0, 0, 64 * ONE, 0, W])).expect("open");
    assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((32, 64)));
}

#[test]
fn hevc_pixel_format_comes_from_hvcc() {
    for (chroma, bits, want) in [(1, 8, "YUV 4:2:0 8-bit"), (1, 10, "YUV 4:2:0 10-bit"), (2, 8, "YUV 4:2:2 8-bit"), (2, 10, "YUV 4:2:2 10-bit")] {
        let c = filmcraft_isobmff::HevcConfig { general_profile_idc: 1, chroma_format_idc: chroma, bit_depth_luma: bits, ..Default::default() };
        assert_eq!(pixfmt_label(&CodecConfig::Hevc(c)), want);
    }
}

/// A High-profile SPS NAL unit (ITU-T H.264 §7.3.2.1.1) with the given chroma format and bit depth, 16×16.
fn high_sps(profile: u8, chroma: u32, bits: u32) -> Vec<u8> {
    let mut w = filmcraft_bitstream::BitWriter::new();
    w.write_bits(0x67, 8);
    w.write_bits(profile as u32, 8);
    w.write_bits(0, 8); // constraint flags
    w.write_bits(30, 8); // level
    w.write_ue(0); // seq_parameter_set_id
    w.write_ue(chroma);
    if chroma == 3 {
        w.write_bit(false); // separate_colour_plane_flag
    }
    w.write_ue(bits - 8); // luma
    w.write_ue(bits - 8); // chroma
    w.write_bits(0, 2); // no transform bypass, no scaling matrices
    w.write_ue(0); // log2_max_frame_num_minus4
    w.write_ue(2); // pic_order_cnt_type
    w.write_ue(1); // max_num_ref_frames
    w.write_bit(false); // gaps_in_frame_num_allowed
    w.write_ue(0); // pic_width_in_mbs_minus1
    w.write_ue(0); // pic_height_in_map_units_minus1
    w.write_bits(0b110, 3); // frame_mbs_only, direct_8x8_inference, no cropping
    w.write_bit(false); // no VUI
    w.rbsp_trailing();
    w.finish()
}

#[test]
fn avc_pixel_format_comes_from_avcc_not_the_profile() {
    let avc = |profile: u8, sps: Vec<u8>, ext: Vec<u8>| CodecConfig::Avc(filmcraft_isobmff::AvcConfig { profile, sps: vec![sps], ext, ..Default::default() });
    // High 4:2:2 at 10 and 8 bits, from the avcC extension (chroma_format 2, bit_depth_luma_minus8)
    assert_eq!(pixfmt_label(&avc(122, high_sps(122, 2, 10), vec![0xFE, 0xFA, 0xFA, 0])), "YUV 4:2:2 10-bit");
    assert_eq!(pixfmt_label(&avc(122, high_sps(122, 2, 8), vec![0xFE, 0xF8, 0xF8, 0])), "YUV 4:2:2 8-bit");
    // no extension (or not a valid one): the SPS says
    assert_eq!(pixfmt_label(&avc(122, high_sps(122, 2, 10), Vec::new())), "YUV 4:2:2 10-bit");
    assert_eq!(pixfmt_label(&avc(110, high_sps(110, 1, 10), vec![0, 0, 0, 0])), "YUV 4:2:0 10-bit");
    assert_eq!(pixfmt_label(&avc(244, high_sps(244, 3, 10), Vec::new())), "YUV 4:4:4 10-bit");
    // an unreadable SPS and no extension: unknown, not a guess
    assert_eq!(pixfmt_label(&avc(122, vec![0x67, 122], Vec::new())), "");
    // the SPS outranks the extension: an avcC claiming 4:0:0 for a 4:2:0 stream labels 4:2:0 (#1959)
    assert_eq!(pixfmt_label(&avc(100, high_sps(100, 1, 8), vec![0xFC, 0xF8, 0xF8, 0])), "YUV 4:2:0 8-bit");
    // only without a readable SPS does the extension speak for itself
    assert_eq!(pixfmt_label(&avc(100, vec![0x67, 100], vec![0xFC, 0xF8, 0xF8, 0])), "YUV 4:0:0 8-bit");
}

/// An HEVC Main SPS NAL unit (ITU-T H.265 §7.3.2.2) with the given chroma format and bit depth, 64×64.
fn hevc_sps(chroma: u32, bits: u32) -> Vec<u8> {
    let mut w = filmcraft_bitstream::BitWriter::new();
    w.write_bits(0, 4); // vps id
    w.write_bits(0, 3); // max_sub_layers_minus1
    w.write_bits(1, 1); // temporal_id_nesting
    // profile_tier_level: Main, level 3.1
    w.write_bits(0, 2);
    w.write_bits(0, 1);
    w.write_bits(1, 5);
    w.write_bits(0x6000_0000, 32);
    w.write_bits(0b1001, 4);
    w.write_bits(0, 32);
    w.write_bits(0, 11);
    w.write_bits(0, 1);
    w.write_bits(93, 8);
    w.write_ue(0); // sps id
    w.write_ue(chroma);
    if chroma == 3 {
        w.write_bit(false); // separate_colour_plane
    }
    w.write_ue(64);
    w.write_ue(64);
    w.write_bits(0, 1); // conformance window
    w.write_ue(bits - 8); // luma
    w.write_ue(bits - 8); // chroma
    w.write_ue(4); // log2_max_poc_lsb_minus4
    w.write_bits(1, 1); // sub_layer_ordering_info_present
    w.write_ue(4);
    w.write_ue(0);
    w.write_ue(0);
    w.write_ue(0); // min CB 8
    w.write_ue(1); // CTB 16
    w.write_ue(0); // min TB 4
    w.write_ue(2); // max TB 16
    w.write_ue(0);
    w.write_ue(0);
    w.write_bits(0, 1); // scaling lists
    w.write_bits(0, 1); // amp
    w.write_bits(0, 1); // sao
    w.write_bits(0, 1); // pcm
    w.write_ue(0); // num_short_term_ref_pic_sets
    w.write_bits(0, 1); // long_term_ref_pics_present
    w.write_bits(0, 1); // temporal mvp
    w.write_bits(0, 1); // strong intra smoothing
    w.write_bits(0, 1); // vui
    w.write_bits(0, 1); // extensions
    w.rbsp_trailing();
    let mut nal = vec![33 << 1, 1];
    nal.extend(filmcraft_bitstream::escape_rbsp(&w.finish()));
    nal
}

/// The hvcC's own chroma/bit-depth fields can be left at 0 by a muxer: the SPS it carries says.
#[test]
fn hevc_pixel_format_prefers_the_sps_over_the_hvcc_fields() {
    let with_sps = |chroma: u32, bits: u32, field_chroma: u8, field_bits: u8| {
        let arrays = vec![filmcraft_isobmff::HevcNalArray { completeness: true, nal_type: 33, nalus: vec![hevc_sps(chroma, bits)] }];
        CodecConfig::Hevc(filmcraft_isobmff::HevcConfig {
            general_profile_idc: 1,
            chroma_format_idc: field_chroma,
            bit_depth_luma: field_bits,
            arrays,
            ..Default::default()
        })
    };
    assert_eq!(pixfmt_label(&with_sps(1, 8, 0, 0)), "YUV 4:2:0 8-bit", "hvcC fields at 0, SPS 4:2:0");
    assert_eq!(pixfmt_label(&with_sps(2, 10, 1, 8)), "YUV 4:2:2 10-bit", "the SPS outranks the fields");
    assert_eq!(pixfmt_label(&with_sps(3, 12, 3, 12)), "YUV 4:4:4 12-bit");
    // no SPS in the record: its fields
    let bare = CodecConfig::Hevc(filmcraft_isobmff::HevcConfig { general_profile_idc: 1, chroma_format_idc: 1, bit_depth_luma: 10, ..Default::default() });
    assert_eq!(pixfmt_label(&bare), "YUV 4:2:0 10-bit");
}

/// A one-frame 32×16 ProRes MOV with the given profile, chroma format and fourcc.
fn prores_mov(profile: craft_video::prores::Profile, fourcc: &[u8; 4], chroma: craft_video::prores::ChromaFormat, alpha: bool) -> Arc<[u8]> {
    let (w, h) = (32u32, 16u32);
    let fr = craft_video::prores::Frame::new(w, h, chroma, if chroma == craft_video::prores::ChromaFormat::Yuv444 { 12 } else { 10 }, alpha)
        .expect("valid ProRes test frame");
    let data = craft_video::prores::Encoder::new(profile, w, h).encode(&fr).expect("encode");
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let t = mux.add_track(TrackConfig::new(SampleEntry::prores(FourCc(*fourcc), w as u16, h as u16), 25)).expect("track");
    mux.write_sample(t, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    mux.finish().expect("finish").into_inner().into()
}

/// `ap4h` / `ap4x` don't imply alpha: the frame header's alpha_channel_type does.
#[test]
fn prores_alpha_comes_from_the_frame_header() {
    use craft_video::prores::{ChromaFormat, Profile};
    for (profile, fourcc, chroma, alpha, want) in [
        (Profile::P4444, b"ap4h", ChromaFormat::Yuv444, false, "YUV 4:4:4 12-bit"),
        (Profile::P4444, b"ap4h", ChromaFormat::Yuv444, true, "YUVA 4:4:4 12-bit"),
        (Profile::P4444Xq, b"ap4x", ChromaFormat::Yuv444, false, "YUV 4:4:4 12-bit"),
        (Profile::Hq, b"apch", ChromaFormat::Yuv422, false, "YUV 4:2:2 10-bit"),
    ] {
        let s = Mp4Source::open("p.mov", prores_mov(profile, fourcc, chroma, alpha)).expect("open");
        let v = s.info().video.as_ref().expect("video");
        assert_eq!((v.pixel_format.as_str(), v.has_alpha), (want, alpha), "{}", String::from_utf8_lossy(fourcc));
    }
}

/// [`prores_mov`] with its sample entry retyped `icod`: an Apple Intermediate Codec MOV as far as
/// the demuxer can tell (there is no AIC encoder to make a real one).
fn aic_mov() -> Arc<[u8]> {
    let mut b = prores_mov(craft_video::prores::Profile::Hq, b"apch", craft_video::prores::ChromaFormat::Yuv422, false).to_vec();
    // stsd (ISO/IEC 14496-12 §8.5.2): type, version/flags, entry_count, then the first entry's size and type
    let k = b.windows(4).position(|x| x == b"stsd").expect("stsd") + 16;
    assert_eq!(&b[k..k + 4], b"apch");
    b[k..k + 4].copy_from_slice(b"icod");
    b.into()
}

/// #3646: Apple Intermediate Codec has no published specification and no decoder here. Probe names
/// it, and so do the errors a frame request and both decoder constructors return, instead of
/// "no decoder for unknown video".
#[test]
fn apple_intermediate_codec_is_named_though_nothing_decodes_it() {
    let s = Mp4Source::open("aic.mov", aic_mov()).expect("open");
    assert_eq!(s.info().video.as_ref().map(|v| v.codec.as_str()), Some("Apple Intermediate Codec"));
    let why = "no decoder for Apple Intermediate Codec video";
    match s.video_frame(FrameRequest::full(Tick::ZERO)) {
        Err(MediaError::Unsupported(e)) => assert_eq!(e, why),
        other => panic!("expected the no-decoder error, got {:?}", other.map(|_| ())),
    }
    let entry = &s.file.tracks[s.vtrack.expect("video track")].entries[0];
    for r in [crate::make_video_decoder(entry), crate::software_video_decoder(entry)] {
        match r {
            Err(CodecError::Unsupported(e)) => assert_eq!(e, why),
            Err(e) => panic!("expected the no-decoder error, got {e}"),
            Ok(_) => panic!("a decoder accepted Apple Intermediate Codec"),
        }
    }
}

#[test]
fn rtmd_fields_parse_and_reject_damaged_metadata() {
    let rate = FrameRate::FPS_59_94;
    // 03:37:12:34, non-drop (a Sony FX3/a6400 XAVC header).
    let mut s = [0u8; 24];
    s[0x0d..0x12].copy_from_slice(&[3, 37, 12, 0, 34]);
    assert_eq!(rtmd_fields(&s, rate), Some((3, 37, 12, 34, false)));
    s[0x10] = 1;
    assert_eq!(rtmd_fields(&s, rate), Some((3, 37, 12, 34, true)));
    // Too short to hold the block: no fields, no panic.
    assert_eq!(rtmd_fields(&[0u8; 6], rate), None);
    // Damaged fields are rejected rather than normalized into a plausible time.
    for bad in [[3, 37, 12, 0, 60], [3, 60, 0, 0, 0], [24, 0, 0, 0, 0], [0, 0, 60, 0, 0]] {
        let mut b = [0u8; 24];
        b[0x0d..0x12].copy_from_slice(&bad);
        assert_eq!(rtmd_fields(&b, rate), None, "{bad:?}");
    }
}

#[test]
fn rtmd_fields_reject_drop_frame_skipped_labels() {
    let df = |h, m, s, f| {
        let mut b = [0u8; 24];
        b[0x0d..0x12].copy_from_slice(&[h, m, s, 1, f]);
        rtmd_fields(&b, FrameRate::FPS_59_94)
    };
    // At 59.94 DF, frames 00-03 of a non-tenth minute are skipped, so they never occur.
    assert_eq!(df(0, 1, 0, 0), None);
    assert_eq!(df(0, 1, 0, 3), None);
    assert_eq!(df(0, 1, 0, 4), Some((0, 1, 0, 4, true)));
    assert_eq!(df(0, 10, 0, 0), Some((0, 10, 0, 0, true))); // tenth minute: label exists
    assert_eq!(df(0, 1, 1, 0), Some((0, 1, 1, 0, true))); // seconds > 0: label exists
    // At 29.97 DF only frames 00-01 are skipped.
    let df30 = |m, s, f| {
        let mut b = [0u8; 24];
        b[0x0d..0x12].copy_from_slice(&[0, m, s, 1, f]);
        rtmd_fields(&b, FrameRate::FPS_29_97)
    };
    assert_eq!(df30(1, 0, 0), None);
    assert_eq!(df30(1, 0, 2), Some((0, 1, 0, 2, true)));
}

/// Android phones (`VID….mp4`, HEVC 4K60) step decode times by 9 units of 90 kHz a sample and
/// show the pictures 1/60 s apart through composition offsets. The frame rate came from the
/// sample durations and read 10000 fps, so a 4K60 clip in a 4K60 sequence was never native and
/// New Sequence From Clip made a 10000 fps sequence.
#[test]
fn frame_rate_follows_the_pictures_not_the_decode_steps() {
    let n = 12u16;
    // decode time 9·k, presentation time 1500·k; the last sample runs to the end of the clip
    let samples: Vec<(u32, i32)> = (0..n).map(|k| (if k + 1 < n { 9 } else { 1500 * u32::from(n) - 9 * u32::from(n - 1) }, 1491 * i32::from(k))).collect();
    let src = timed_prores("VID20261022185143.mp4", &samples);
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_60));
    let luma = |k: i64| {
        let f = src.video_frame(FrameRequest::full(Tick::from_rational(k, 1, 60))).expect("frame");
        let l = f.luma8();
        l.iter().map(|&v| u32::from(v)).sum::<u32>() / l.len().max(1) as u32
    };
    let seen: Vec<u32> = (0..i64::from(n)).map(luma).collect();
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "one picture per frame, in order: {seen:?}");
}

#[test]
fn picture_durations_ignore_order_repeats_and_hostile_times() {
    assert_eq!(picture_durations([0i64, 3000, 1500, 4500].into_iter()), vec![1500, 1500, 1500]);
    assert!(picture_durations([7i64, 7, 7].into_iter()).is_empty());
    assert!(picture_durations(std::iter::empty()).is_empty());
    assert_eq!(picture_durations([i64::MIN, 0, i64::MAX].into_iter()), Vec::<u32>::new(), "gaps past u32 are left out");
}

/// A 64×32 ProRes MOV at 90 kHz with one sample per (duration, composition offset), each picture
/// brighter than the one before.
fn timed_prores(name: &str, samples: &[(u32, i32)]) -> Mp4Source {
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let t = mux.add_track(TrackConfig::new(SampleEntry::prores(FourCc(*b"apch"), 64, 32), 90_000)).expect("track");
    for (k, &(duration, composition_offset)) in samples.iter().enumerate() {
        let mut fr = craft_video::prores::Frame::new(64, 32, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
        fr.y.fill(100 + (60 * k as u16) % 900);
        let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, 64, 32).encode(&fr).expect("encode");
        mux.write_sample(t, WriteSample { data: &data, duration, composition_offset, is_sync: true }).expect("sample");
    }
    Mp4Source::open(name, mux.finish().expect("finish").into_inner().into()).expect("open")
}

/// 59.94 fps over 90 kHz: a frame lasts 1501.5 units, so the samples alternate 1501 and 1502 and
/// their median alone reads 59.92 fps.
#[test]
fn frame_rate_of_durations_rounded_to_the_timescale() {
    let src = timed_prores("a.mov", &(0..24).map(|k| (1501 + k % 2, 0)).collect::<Vec<_>>());
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_59_94));
}

/// #1282: phones stamp pictures just off their grid. 60 fps samples with every other picture 10
/// units late are 1510 and 1490 apart, whose median alone reads 59.60 fps (and their slope 60).
#[test]
fn frame_rate_of_pictures_just_off_their_grid() {
    let src = timed_prores("a.mov", &(0..24).map(|k| (1500, if k % 2 == 1 { 10 } else { 0 })).collect::<Vec<_>>());
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_60));
}

/// A picture far after the others (a gap of about 2^31 units) is left out of the mean rather than
/// overflowing the comparison with the median (a panic in a checked build).
#[test]
fn frame_rate_ignores_a_gap_of_2_to_the_31() {
    let src = timed_prores("a.mov", &(0..24).map(|k| (1500, if k == 23 { 2_000_000_000 } else { 0 })).collect::<Vec<_>>());
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_60));
}

/// 60 fps pictures that shift 10 units once, halfway: one picture 1510 units after the one before.
#[test]
fn frame_rate_of_pictures_shifted_once() {
    let src = timed_prores("a.mov", &(0..24).map(|k| (1500, if k >= 12 { 10 } else { 0 })).collect::<Vec<_>>());
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_60));
}

/// 29.97 fps with B-frames, stored the way the Android phones step their decode times (1 unit a
/// sample): each P picture comes before the two B pictures it is shown after, so the pictures are
/// 3003 units apart only once sorted by the time they are shown. In stored order they read 3, -2
/// and 1 frames apart, and the durations read 90000 fps.
#[test]
fn frame_rate_of_b_frames_sorts_the_pictures_by_the_time_they_are_shown() {
    // shown as 0, 3, 1, 2, 6, 4, 5, …: an I picture, then a P and its two B pictures in turn
    let shown: Vec<i32> = std::iter::once(0).chain((0..8).flat_map(|g| [3 * g + 3, 3 * g + 1, 3 * g + 2])).collect();
    let n = shown.len() as i32;
    let samples: Vec<(u32, i32)> = (0..n).map(|k| (if k + 1 < n { 1 } else { 3003 * n as u32 }, shown[k as usize] * 3003 - k)).collect();
    let src = timed_prores("VID20261101120000.mp4", &samples);
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_29_97));
}

/// A track of one picture has no time from one picture to the next: its duration stands in.
#[test]
fn frame_rate_of_a_single_picture_comes_from_its_duration() {
    let src = timed_prores("a.mov", &[(1500, 0)]);
    assert_eq!(src.info().video.as_ref().map(|v| v.frame_rate), Some(FrameRate::FPS_60));
}
