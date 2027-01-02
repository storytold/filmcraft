use super::*;
use filmcraft_isobmff::{Brand, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_media::FrameRequest;

#[test]
fn raw_mov_depth_controls_alpha_and_channel_order() {
    let argb = [0, 11, 22, 33, 128, 44, 55, 66];
    let rgb = [11, 22, 33, 44, 55, 66];
    for (depth, data, expected) in [(32, argb.as_slice(), [11, 22, 33, 0, 44, 55, 66, 128]), (24, rgb.as_slice(), [11, 22, 33, 255, 44, 55, 66, 255])] {
        // Use the writer's plain visual sample entry, then retype it as raw video as in aic_mov.
        let mut entry = SampleEntry::prores(FourCc(*b"apch"), 2, 1);
        entry.video.as_mut().expect("video").depth = depth;
        let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
        let track = mux.add_track(TrackConfig::new(entry, 25)).expect("track");
        mux.write_sample(track, WriteSample { data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
        let mut bytes = mux.finish().expect("finish").into_inner();
        let at = bytes.windows(4).position(|w| w == b"stsd").expect("stsd") + 16;
        assert_eq!(&bytes[at..at + 4], b"apch");
        bytes[at..at + 4].copy_from_slice(b"raw ");

        let source = Mp4Source::open("raw.mov", bytes.into()).expect("open");
        assert_eq!(source.info().video.as_ref().expect("video").has_alpha, depth == 32);
        let frame = source.video_frame(FrameRequest::full(Tick::ZERO)).expect("frame");
        let filmcraft_frame::PixelData::Rgba8(pixels) = &frame.data else { panic!("expected RGBA") };
        assert_eq!(pixels.as_slice(), expected);
    }
}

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

/// A file cut short can lose every picture of its first video track and hold the next one's. The
/// source plays the next one, and names it, so that a reader that decodes the file's video itself
/// (the browser's) decodes the same track.
#[test]
fn a_cut_file_plays_and_names_the_first_video_track_it_holds_pictures_of() {
    let frame = craft_video::prores::Frame::new(64, 32, craft_video::prores::ChromaFormat::Yuv422, 10, false).expect("valid ProRes test frame");
    let data = craft_video::prores::Encoder::new(craft_video::prores::Profile::Hq, 64, 32).encode(&frame).expect("encode");
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).expect("writer");
    let [lost, held] = [0, 1].map(|_| mux.add_track(TrackConfig::new(SampleEntry::prores(FourCc(*b"apch"), 64, 32), 25)).expect("track"));
    for track in [held, lost] {
        mux.write_sample(track, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    }
    let whole: Vec<u8> = mux.finish_faststart().expect("finish").into_inner();
    let open = |bytes: &[u8]| Mp4Source::open("two.mov", bytes.into()).expect("open");
    let source = open(&whole);
    assert_eq!(source.video_track(), Some(0), "the whole file");
    let cut = open(&whole[..source.file.tracks[0].samples[0].offset as usize + 1]);
    assert_eq!(cut.video_track(), Some(1), "cut inside the first track's only picture");
    cut.video_frame(FrameRequest::full(Tick::ZERO)).expect("the second track's picture");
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

/// #2183. Generated RGB pictures and mono PCM. Picture 1 starts at 8034.
/// The earlier picture is 2700 units before it, not a full 3000-unit nominal frame.
fn edited_movie(media_time: i64) -> Arc<[u8]> {
    use filmcraft_isobmff::{Edit, PcmConfig};

    let options = WriterOptions { movie_timescale: 90_000, ..WriterOptions::new(Brand::Mov) };
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), options).expect("writer");
    let mut entry = SampleEntry::prores(FourCc(*b"apch"), 2, 1);
    entry.video.as_mut().expect("video").depth = 24;
    let mut cfg = TrackConfig::new(entry, 90_000);
    cfg.edits = vec![Edit { segment_duration: 12_000, media_time, media_rate: 0x10000 }];
    let video = mux.add_track(cfg).expect("video");
    let pcm = SampleEntry::pcm(PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: 1, sample_rate: 48_000.0 });
    let audio = mux.add_track(TrackConfig::new(pcm, 48_000)).expect("audio");

    // In decode order. Relative to picture 1 the presentation times are -2700, 0, 6000, 3150, 9000.
    for (id, duration, composition_offset) in [(0, 2700, 5334), (1, 3150, 5334), (3, 3000, 8184), (2, 2850, 2334), (4, 3300, 5334)] {
        mux.write_sample(video, WriteSample { data: &[id; 6], duration, composition_offset, is_sync: true }).expect("picture");
    }
    // 3150 / 90000 s is sample 1680 at 48 kHz.
    let samples: Vec<u8> = (0..6400).flat_map(|i| (if i == 1680 { i16::MAX } else { 0 }).to_le_bytes()).collect();
    mux.write_sample(audio, WriteSample { data: &samples, duration: 6400, composition_offset: 0, is_sync: true }).expect("PCM");
    let mut bytes = mux.finish().expect("finish").into_inner();
    // Retype the plain visual entry as RGB24, as in raw_mov_depth_controls_alpha_and_channel_order.
    patch_u32(&mut bytes, b"stsd", 12, u32::from_be_bytes(*b"raw "));
    bytes.into()
}

#[test]
fn an_edit_inside_a_picture_opens_on_that_picture() {
    let src = Mp4Source::open("inside.mov", edited_movie(8039)).expect("open");
    // The second visible picture starts 3145 track units into the edit.
    for (at, expected) in [(0, 1), (3144, 1), (3145, 2), (0, 1)] {
        let frame = src.video_frame(FrameRequest::full(Tick::from_rational(at, 1, 90_000))).expect("frame");
        let filmcraft_frame::PixelData::Rgba8(pixels) = &frame.data else { panic!("expected RGBA") };
        assert_eq!(pixels[0], expected, "picture at track time {at}");
    }
}

#[test]
fn edited_video_keeps_the_picture_change_at_the_pcm_impulse() {
    const IMPULSE: i64 = 1680;
    let bytes = edited_movie(8034);
    for order in [[0, 1679, 1680, 1681, 3200, 4800], [1680, 4800, 1679, 3200, 0, 1681]] {
        let src = Mp4Source::open("edited.mov", bytes.clone()).expect("open");
        for at in order {
            let sound = src.audio(at, 1, 48_000).expect("audio");
            assert_eq!(sound.channels[0][0] > 0.9, at == IMPULSE, "PCM at {at}");
            let frame = src.video_frame(FrameRequest::full(Tick::from_rational(at, 1, 48_000))).expect("frame");
            let filmcraft_frame::PixelData::Rgba8(pixels) = &frame.data else { panic!("expected RGBA") };
            let expected = [IMPULSE, 3200, 4800].partition_point(|&start| start <= at);
            assert_eq!(usize::from(pixels[0]), expected + 1, "picture at PCM sample {at}");
        }
    }
}

/// Snapping the first visible picture slightly earlier already shows it at zero.
/// Preserve the correction on later frames or the second request repeats the first picture.
#[test]
fn an_earlier_grid_point_at_the_edit_keeps_later_pictures_on_time() {
    let options = WriterOptions { movie_timescale: 90_000, ..WriterOptions::new(Brand::Mov) };
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), options).expect("writer");
    let mut entry = SampleEntry::prores(FourCc(*b"apch"), 2, 1);
    entry.video.as_mut().expect("video").depth = 24;
    let mut cfg = TrackConfig::new(entry, 90_000);
    cfg.edits = vec![filmcraft_isobmff::Edit { segment_duration: 11_910, media_time: 3090, media_rate: 0x10000 }];
    let video = mux.add_track(cfg).expect("video");
    for (id, duration) in (0u8..).zip([3090, 3090, 3000, 3000, 2820]) {
        mux.write_sample(video, WriteSample { data: &[id; 6], duration, composition_offset: 0, is_sync: true }).expect("picture");
    }
    let mut bytes = mux.finish().expect("finish").into_inner();
    patch_u32(&mut bytes, b"stsd", 12, u32::from_be_bytes(*b"raw "));
    let src = Mp4Source::open("rounded.mov", bytes.into()).expect("open");
    for n in 0..4 {
        let frame = src.video_frame(FrameRequest::full(Tick::from_rational(n, 1, 30))).expect("frame");
        let filmcraft_frame::PixelData::Rgba8(pixels) = &frame.data else { panic!("expected RGBA") };
        assert_eq!(i64::from(pixels[0]), n + 1);
    }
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

/// DNx and ProRes say in their first frame header what their sample entry doesn't: which DNx it
/// is, the pixel format and whether the frames carry alpha. A first frame still being fetched fails
/// the open, which the media pool and the web import retry once the bytes are there, instead of
/// opening with the entry's defaults; the retried open has what a desktop open has. One that can't
/// be read opens with the defaults.
#[test]
fn a_dnx_or_prores_first_frame_being_fetched_fails_the_open() {
    use crate::tests::FetchingOnce;
    use craft_video::{dnx, prores};
    use filmcraft_media::{pending, reader::open_reader};
    let picture = dnx::Frame::new(64, 32, dnx::ChromaFormat::Yuv422, 10, false);
    let picture = dnx::Encoder::new(dnx::Profile::Hqx, 64, 32).expect("encoder").encode(&picture).expect("encode");
    let movies = [
        ("DNxHR HQX", crate::tests::one_sample_mp4(SampleEntry::dnx(FourCc(*b"AVdh"), 64, 32), &picture)),
        ("ProRes 4444 with alpha", prores_mov(prores::Profile::P4444, b"ap4h", prores::ChromaFormat::Yuv444, true)),
    ];
    let info = |s: &dyn MediaSource| s.info().video.as_ref().map(|v| (v.codec.clone(), v.pixel_format.clone(), v.has_alpha));
    for (what, bytes) in movies {
        let desktop = info(&Mp4Source::open("clip.mov", bytes.clone()).expect("open"));
        let at = filmcraft_isobmff::open(&bytes[..]).expect("index").tracks[0].samples[0].offset;
        let fetching = Arc::new(FetchingOnce::new(bytes.clone(), at));
        let _ = pending::take();
        assert!(open_reader("clip.mov", fetching.clone(), &crate::reader_openers(), &[]).is_err(), "{what}: opened while its first frame was being fetched");
        assert!(pending::take(), "{what}: the deferred read is left for the caller to retry");
        let source = open_reader("clip.mov", fetching, &crate::reader_openers(), &[]).expect("open once the frame is there");
        assert_eq!(info(&*source), desktop, "{what}: the retried open");
        let oversized = Arc::new(NeverFetched { bytes: with_first_sample_size(&bytes, crate::MAX_SAMPLE_BYTES as u32 + 1), at });
        let source = open_reader("clip.mov", oversized, &crate::reader_openers(), &[]).expect("a first frame over the size limit isn't waited for");
        assert!(!pending::take(), "{what}: nothing is left to retry");
        assert!(info(&*source).is_some_and(|unread| Some(unread) != desktop), "{what}: over the size limit, opened with the entry's defaults");
        let damaged = Arc::new(FetchingOnce::failing(bytes, at, || std::io::Error::other("a damaged disk")));
        let source = open_reader("clip.mov", damaged, &crate::reader_openers(), &[]).expect("a first frame that can't be read doesn't fail the open");
        assert!(info(&*source).is_some_and(|unread| Some(unread) != desktop), "{what}: opened with the entry's defaults");
    }
}

/// A reader for a file of `bytes` padded past the size limit, which reads as zeros: its first frame
/// at `at` is inside the file and its bytes never arrive, so an open that waited for them would
/// never be served.
struct NeverFetched {
    bytes: Arc<[u8]>,
    at: u64,
}

impl filmcraft_media::reader::ByteReader for NeverFetched {
    fn len(&self) -> u64 {
        self.bytes.len() + crate::MAX_SAMPLE_BYTES + 1
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if offset == self.at {
            return Err(filmcraft_media::pending::would_block());
        }
        buf.fill(0);
        let held = usize::try_from(offset).ok().and_then(|from| self.bytes.get(from..)).unwrap_or_default();
        let n = held.len().min(buf.len());
        buf[..n].copy_from_slice(&held[..n]);
        Ok(())
    }
}

/// `movie` with its sample table giving the first sample `size` bytes, whatever the file holds.
fn with_first_sample_size(movie: &[u8], size: u32) -> Arc<[u8]> {
    let mut movie = movie.to_vec();
    let at = movie.windows(4).position(|w| w == b"stsz").expect("a sample table");
    // after the version and flags, one size that every sample shares, or 0 and a size per sample
    let field = if movie[at + 8..at + 12] == [0; 4] { at + 16 } else { at + 8 };
    movie[field..field + 4].copy_from_slice(&size.to_be_bytes());
    movie.into()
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

/// H.264 with B-frames, a 25 fps 64×64 MP4 whose picture `k` has luma `20 + 6k`: `offsets` writes the
/// composition offsets, which say in which order the pictures are shown.
fn b_frame_mp4(n: usize, offsets: bool) -> Vec<u8> {
    b_frame_cut(n, offsets, 0, &[], None)
}

/// [`b_frame_mp4`] from the stored picture `from` on, the samples `instant` with no duration, played
/// from the media time `start`.
fn b_frame_cut(n: usize, offsets: bool, from: usize, instant: &[usize], start: Option<i64>) -> Vec<u8> {
    use craft_video::h264::{Encoder, EncoderConfig, PacketFormat, YuvFrame};
    let mut enc = Encoder::new(EncoderConfig { format: PacketFormat::LengthPrefixed, ..EncoderConfig::new(64, 64, 25, 1) }).expect("encoder");
    let chroma = vec![128u8; 32 * 32];
    let mut packets = Vec::new();
    for k in 0..n {
        let y = vec![luma_of(k); 64 * 64];
        packets.extend(enc.try_encode(&YuvFrame { y: &y, u: &chroma, v: &chroma, y_stride: 64, uv_stride: 32 }, k as i64).expect("encode"));
    }
    packets.extend(enc.flush());
    assert!(packets.windows(2).any(|p| p[1].pts < p[0].pts), "the stream has no B-frames");
    let entry = SampleEntry::avc(filmcraft_isobmff::AvcConfig::parse(&enc.avcc()).expect("avcC"), 64, 64);
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    let t = mux.add_track(TrackConfig { media_start: start, ..TrackConfig::new(entry, 25) }).expect("track");
    for (i, p) in packets[from..].iter().enumerate() {
        let composition_offset = if offsets { (p.pts - p.dts) as i32 } else { 0 };
        let duration = u32::from(!instant.contains(&i));
        mux.write_sample(t, WriteSample { data: &p.data, duration, composition_offset, is_sync: p.keyframe || i == 0 }).expect("sample");
    }
    mux.finish_faststart().expect("finish").into_inner()
}

fn luma_of(k: usize) -> u8 {
    20u8.wrapping_add(6u8.wrapping_mul(k as u8))
}

/// The pictures `src` shows at frames `0..n`, known by their luma.
fn shown(src: &Mp4Source, n: usize) -> Vec<usize> {
    let picture = |k: usize| {
        let f = src.video_frame(FrameRequest::full(Tick::from_rational(k as i64, 1, 25))).expect("frame");
        let y = i32::from(crate::tests::yuv_bytes(&f)[32 * 64 + 32]);
        (0..n).min_by_key(|&k| (i32::from(luma_of(k)) - y).abs()).expect("a picture")
    };
    (0..n).map(picture).collect()
}

/// #5320: an MP4 that leaves out the composition offsets of its B-frames has only decode times. Its
/// pictures were shown, and exported, in the order they are stored in: a few forward, one back.
#[test]
fn b_frames_without_composition_offsets_play_in_order() {
    let open = |bytes: Vec<u8>| Mp4Source::open("b.mp4", bytes.into()).expect("open");
    let n = 30;
    let in_order: Vec<usize> = (0..n).collect();
    assert_eq!(shown(&open(b_frame_mp4(n, true)), n), in_order);
    let bare = b_frame_mp4(n, false);
    let src = open(bare.clone());
    assert_eq!(shown(&src, n), in_order);
    assert_eq!(src.info().duration, Tick::from_rational(n as i64, 1, 25));
    // a file cut short keeps the order of the pictures it still has
    let last = src.file.tracks[0].samples[19];
    let cut = open(bare[..(last.offset + u64::from(last.size)) as usize].to_vec());
    let pictures = shown(&cut, n);
    assert!(pictures.windows(2).all(|p| p[0] <= p[1]), "{pictures:?}");
    assert_eq!(pictures[..16], in_order[..16]);
}

/// Samples of no duration give two pictures the same time, and say as little about their order as
/// times that only go up: one of the two is passed over, and the rest play in order.
#[test]
fn b_frames_without_composition_offsets_play_in_order_past_samples_of_no_duration() {
    let n = 30;
    for instant in [&[7][..], &[0, 12], &[4, 5]] {
        let src = Mp4Source::open("b.mp4", b_frame_cut(n, false, 0, instant, None).into()).expect("open");
        let pictures = &shown(&src, n)[..n - instant.len()];
        assert!(pictures.windows(2).all(|p| p[0] < p[1]), "{instant:?}: {pictures:?}");
        assert_eq!(pictures.last(), Some(&(n - 1)), "{instant:?}");
    }
}

/// A stream copy cut from the middle of a movie (`ffmpeg -ss … -c copy`) starts at the keyframe
/// before the cut, and its edit list hides the pictures up to it.
#[test]
fn b_frames_without_composition_offsets_play_in_order_from_the_start_of_the_edit() {
    let (n, start) = (30, 5);
    let src = Mp4Source::open("cut.mp4", b_frame_cut(n, false, 0, &[], Some(start as i64)).into()).expect("open");
    assert_eq!(src.file.tracks[0].edit_offset, -(start as i64));
    assert_eq!(shown(&src, n)[..n - start], (start..n).collect::<Vec<_>>());
    assert_eq!(src.info().duration, Tick::from_rational((n - start) as i64, 1, 25));
}

/// The first picture of such a cut need not be an IDR one: the order counts then start anywhere.
#[test]
fn b_frames_without_composition_offsets_are_in_order_when_the_first_picture_is_no_idr() {
    let order = |offsets, from| {
        let src = Mp4Source::open("cut.mp4", b_frame_cut(40, offsets, from, &[], None).into()).expect("open");
        let mut order: Vec<usize> = (0..40 - from).collect();
        order.sort_by_key(|&i| src.file.tracks[0].samples[i].pts);
        order
    };
    for from in 1..12 {
        assert_eq!(order(false, from), order(true, from), "cut before stored picture {from}");
    }
}

/// Where reads go through a cache (the web), the pictures of a file longer than it can't all be read in one open:
/// it opens with the pictures in stored order, instead of being fetched over and over.
#[test]
fn a_file_too_long_for_the_read_cache_is_not_read_for_its_picture_order() {
    use filmcraft_media::reader::{ByteReader, MemReader};
    use std::sync::atomic::{AtomicU64, Ordering};
    struct Farthest(MemReader, AtomicU64);
    impl ByteReader for Farthest {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.1.fetch_max(offset, Ordering::Relaxed);
            self.0.read_at(offset, buf)
        }
    }
    let n = REORDER_PROBE + 20;
    let reader = std::sync::Arc::new(Farthest(MemReader(b_frame_cut(n, false, 0, &[], None).into()), AtomicU64::new(0)));
    let bytes = crate::Src(reader.clone());
    let mut track = filmcraft_isobmff::open(&bytes).unwrap().tracks.remove(0);
    let times = |t: &filmcraft_isobmff::Track| t.samples.iter().map(|s| s.pts).collect::<Vec<_>>();
    let (stored, last) = (times(&track), track.samples[n - 1]);
    let stretch = last.offset + u64::from(last.size) - track.samples[0].offset;
    reader.1.store(0, Ordering::Relaxed);
    assert!(!order_pictures(&mut track, n, &bytes, stretch - 1).unwrap());
    assert!(times(&track) == stored && reader.1.load(Ordering::Relaxed) < last.offset);
    assert!(order_pictures(&mut track, n, &bytes, stretch).unwrap());
    assert_ne!(times(&track), stored);
}

/// The picture order is read from every sample: while one is still being fetched the open fails, to
/// be tried again, instead of keeping the stored order for as long as the clip is open.
#[test]
fn picture_order_waits_for_a_sample_being_fetched() {
    use filmcraft_media::{pending, reader::ByteReader};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Fetching(Vec<u8>, u64, AtomicBool);
    impl ByteReader for Fetching {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if offset == self.1 && !self.2.swap(true, Ordering::Relaxed) {
                return Err(pending::would_block());
            }
            buf.copy_from_slice(&self.0[offset as usize..][..buf.len()]);
            Ok(())
        }
    }
    let bytes = b_frame_mp4(30, false);
    let at = Mp4Source::open("b.mp4", bytes.clone().into()).expect("open").file.tracks[0].samples[10].offset;
    let reader = std::sync::Arc::new(Fetching(bytes, at, AtomicBool::new(false)));
    let _ = pending::take();
    assert!(Mp4Source::open_reader("b.mp4", reader.clone()).is_err());
    assert!(pending::take());
    assert_eq!(shown(&Mp4Source::open_reader("b.mp4", reader).expect("open"), 30), (0..30).collect::<Vec<_>>());
}
