//! AAC in AVI, written with craft-media's AviWriter from our encoder's access units: raw after the
//! AudioSpecificConfig in the format header, one a chunk, or in ADTS frames, one a chunk or packed.
//! Read back, the sound is the access units decoded back to back.

use std::io::Cursor;
use std::sync::Arc;

use craft_media::avi::{AudioSpec, AudioTiming, AviWriter, MuxOptions, StreamSpec, WaveFormat};
use filmcraft_media::MediaSource;
use filmcraft_time::Tick;

use crate::AviSource;
use crate::audio_timing_tests::{aac, continuous};
use crate::tests::FetchingOnce;

/// An audio-only AVI of `chunks` whose format header has tag `tag`, declares `rate` and `channels`,
/// and carries `extra` after it; its stream header times each chunk as one access unit.
fn avi_bytes(tag: u16, rate: u32, channels: u16, extra: &[u8], chunks: &[Vec<u8>]) -> Arc<[u8]> {
    avi_timed(per_chunk(1024), tag, rate, channels, extra, chunks)
}

/// A stream header that times each chunk as `samples` samples.
fn per_chunk(samples: u32) -> AudioTiming {
    AudioTiming::Packets { samples_per_packet: samples }
}

/// [`avi_bytes`] with a stream header that times the chunks by `timing`.
fn avi_timed(timing: AudioTiming, tag: u16, rate: u32, channels: u16, extra: &[u8], chunks: &[Vec<u8>]) -> Arc<[u8]> {
    let format =
        WaveFormat { format_tag: tag, channels, sample_rate: rate, avg_bytes_per_sec: 20_000, block_align: 1, bits_per_sample: 16, extra: extra.to_vec() };
    let spec = AudioSpec { format, timing, name: None };
    let mut w = AviWriter::new(Cursor::new(Vec::new()), vec![StreamSpec::Audio(spec)], MuxOptions::default()).unwrap();
    for c in chunks {
        w.write_chunk(0, c, true).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

/// [`avi_bytes`] opened.
fn avi(tag: u16, rate: u32, channels: u16, extra: &[u8], chunks: &[Vec<u8>]) -> AviSource {
    AviSource::open("aac.avi", avi_bytes(tag, rate, channels, extra, chunks)).unwrap()
}

/// `units` as ADTS frames.
fn adts(asc: &[u8], units: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let cfg = craft_audio::aac::AdtsConfig::from_asc_prefix(asc).unwrap();
    units.iter().map(|u| [&cfg.header(u.len()).unwrap()[..], u].concat()).collect()
}

/// `units` as one ADTS frame of that many raw data blocks.
fn adts_blocks(asc: &[u8], units: &[Vec<u8>]) -> Vec<u8> {
    let mut frame = adts(asc, &[units.concat()]).remove(0);
    // number_of_raw_data_blocks_in_frame, one less than the blocks
    frame[6] = (frame[6] & !3) | (units.len() as u8 - 1);
    frame
}

/// `units` joined `n` to a chunk (the last chunk takes what is left).
fn packed(units: &[Vec<u8>], n: usize) -> Vec<Vec<u8>> {
    units.chunks(n).map(<[Vec<u8>]>::concat).collect()
}

/// How many of `units` come before the first larger than half of what a stereo access unit can
/// be: any two of those fit in the size of one unit.
fn pairable(units: &[Vec<u8>]) -> usize {
    units.iter().position(|u| u.len() > crate::audio::max_aac_unit(2) / 2).unwrap_or(units.len())
}

/// (codec label, sample rate, channels) of the stream.
fn described(src: &AviSource) -> (String, u32, u32) {
    let a = &src.info().audio_streams[0];
    (a.codec.clone(), a.sample_rate, a.channels)
}

/// Raw access units, ADTS frames, and ADTS frames after an HEAACWAVEINFO header decode as the units
/// back to back, from the start and from the middle of a fresh source, at the rate and channels
/// the configuration names, whatever the format header says. A damaged unit costs only its own
/// samples and the next unit's overlap with them.
#[test]
fn aac_chunks_play_as_their_access_units() {
    let (asc, units) = aac(48_000);
    let want = continuous(&asc, 48_000, &units);
    let n = want[0].len();
    let framed = adts(&asc, &units);
    // HEAACWAVEINFO: payload type 1 (ADTS), then the profile, structure type and reserved fields
    let heaac = [&[1, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], &asc].concat();
    let layouts: [(&str, u16, u32, u16, &[u8], &[Vec<u8>]); 3] = [
        ("raw", 0xFF, 48_000, 2, &asc, &units),
        ("ADTS, the format header declaring 44.1 kHz mono", 0xFF, 44_100, 1, &[], &framed),
        ("ADTS after HEAACWAVEINFO", 0x1610, 48_000, 2, &heaac, &framed),
    ];
    for (layout, tag, rate, channels, extra, chunks) in layouts {
        let src = avi(tag, rate, channels, extra, chunks);
        assert_eq!(described(&src), ("AAC".into(), 48_000, 2), "{layout}");
        assert!(src.audio(0, n, 48_000).unwrap().channels == want, "{layout}: not the access units back to back");
        let mid = avi(tag, rate, channels, extra, chunks).audio(20_000, 4_800, 48_000).unwrap().channels;
        let worst = mid.iter().zip(&want).flat_map(|(m, w)| m.iter().zip(&w[20_000..24_800]).map(|(x, y)| (x - y).abs())).fold(0.0, f32::max);
        assert!(worst < 1e-3, "{layout}: a read from the middle is {worst} from the read from the start");
    }

    let mut damaged = units.clone();
    damaged[10] = vec![0xA5; damaged[10].len()];
    let got = avi(0xFF, 48_000, 2, &asc, &damaged).audio(0, n, 48_000).unwrap().channels;
    for (g, w) in got.iter().zip(&want) {
        assert!(g[..10 * 1024] == w[..10 * 1024] && g[12 * 1024..] == w[12 * 1024..], "the units around the damaged one");
    }
}

/// ADTS frames after an empty or damaged first chunk name the stream's configuration: it plays,
/// all but the bad chunk and the next one's overlap with it exactly as the units back to back.
#[test]
fn adts_frames_are_found_past_a_bad_first_chunk() {
    let (asc, units) = aac(48_000);
    let want = continuous(&asc, 48_000, &units);
    for (case, first) in [("empty", Vec::new()), ("damaged", vec![0xA5; 300])] {
        let mut chunks = adts(&asc, &units);
        chunks[0] = first;
        let src = avi(0xFF, 48_000, 2, &[], &chunks);
        assert_eq!(described(&src), ("AAC".into(), 48_000, 2), "{case} first chunk");
        let got = src.audio(0, want[0].len(), 48_000).unwrap().channels;
        assert!(got.iter().zip(&want).all(|(g, w)| g[2 * 1024..] == w[2 * 1024..]), "{case} first chunk");
    }
}

/// ADTS frames play wherever the chunks put them: several to a chunk, or cut where a chunk ends,
/// they play as the same frames one a chunk do: as long, the same from the start, and the same
/// from a read inside a chunk's second frame on a fresh source. Every frame is also found when the
/// first chunks hold one frame each and only a later chunk holds more, or part of one: two frames
/// in a chunk no larger than one can be, whatever the header times a chunk as, a frame cut across
/// two chunks, or damaged bytes with frames after them. Chunks that cut a header short
/// hold the same frames: chunks smaller than a header, and a first frame cut after its first byte
/// with the frames after it one a chunk, a header timing each chunk as one frame. A damaged chunk
/// among them whose bytes only look like a header (one naming a reserved rate) hides no frame.
#[test]
fn adts_frames_play_wherever_the_chunks_put_them() {
    let (asc, units) = aac(48_000);
    let frames = adts(&asc, &units);
    let cut_every = |n: usize| -> Vec<Vec<u8>> { frames.concat().chunks(n).map(<[u8]>::to_vec).collect() };
    let (cut, tiny) = (cut_every(1000), cut_every(4));
    let first_cut = [vec![frames[0][..1].to_vec(), frames[0][1..].to_vec()], frames[1..].to_vec()].concat();
    let after_one_a_chunk = |n: usize, to: usize| [frames[..8].to_vec(), packed(&frames[8..to], n)].concat();
    // an ADTS sync word and a 7-byte frame length, but sampling frequency index 15, which is reserved
    let mut false_header = packed(&frames, 2);
    false_header.insert(3, vec![0xFF, 0xF1, 0xFC, 0x80, 0x00, 0xE0, 0x00]);
    // chunks of two that are no larger than one frame can be, which their size does not tell
    let fit = pairable(&frames);
    let last_two = [frames[..fit - 2].to_vec(), vec![frames[fit - 2..fit].concat()]].concat();
    let (start, end) = frames[10].split_at(frames[10].len() / 2);
    let cut_later = [frames[..10].to_vec(), vec![start.to_vec(), end.to_vec()], frames[11..].to_vec()].concat();
    let after_damage = [frames[..8].to_vec(), vec![[vec![0xA5; 3], frames[8..].concat()].concat()]].concat();
    let layouts: [(&str, AudioTiming, usize, Vec<Vec<u8>>, i64); 12] = [
        ("two a chunk", per_chunk(1024), 4, packed(&frames[..4], 2), 1024),
        ("two a chunk, one in the last", per_chunk(1024), frames.len(), packed(&frames, 2), 9 * 1024),
        ("cut every 1000 bytes", per_chunk(1024), frames.len(), cut, 9 * 1024),
        ("cut every 4 bytes, less than a header", per_chunk(1024), frames.len(), tiny, 9 * 1024),
        ("one a chunk, the first cut after its first byte", per_chunk(1024), frames.len(), first_cut, 9 * 1024),
        ("one a chunk, two in the last", per_chunk(1024), fit, last_two, (fit as i64 - 1) * 1024),
        ("one a chunk, a later one cut across two", per_chunk(1024), frames.len(), cut_later, 10 * 1024),
        ("one a chunk, then the rest after damaged bytes", per_chunk(1024), frames.len(), after_damage, 9 * 1024),
        ("one a chunk, then two, the header timing a chunk as two", per_chunk(2048), fit, after_one_a_chunk(2, fit), 9 * 1024),
        ("one a chunk, then two, the header timing the chunks by their bytes", AudioTiming::Bytes, fit, after_one_a_chunk(2, fit), 9 * 1024),
        ("one a chunk, then eight", per_chunk(1024), frames.len(), after_one_a_chunk(8, frames.len()), 9 * 1024),
        ("two a chunk, a damaged chunk among them that looks like a header", per_chunk(1024), frames.len(), false_header, 9 * 1024),
    ];
    for (layout, timing, n, chunks, second) in layouts {
        let (bytes, single) = (avi_timed(timing, 0xFF, 48_000, 2, &[], &chunks), avi_bytes(0xFF, 48_000, 2, &[], &frames[..n]));
        let open = |b: &Arc<[u8]>| AviSource::open("aac.avi", b.clone()).unwrap();
        let read = |b: &Arc<[u8]>, at: i64, len: usize| open(b).audio(at, len, 48_000).unwrap().channels;
        assert_eq!(open(&bytes).info().duration, open(&single).info().duration, "{layout}");
        assert!(read(&bytes, 0, n * 1024) == read(&single, 0, n * 1024), "{layout}: from the start");
        assert!(read(&bytes, second + 300, 1500) == read(&single, second + 300, 1500), "{layout}: from inside a chunk's second frame");
    }
}

/// An ADTS chunk cut short, at the start of the stream, later in it or at its end, holds a frame
/// that lost its end, not one that runs on into the next chunk: it costs its own samples and the
/// next frame's overlap with them, and every other frame keeps its place.
#[test]
fn an_adts_chunk_cut_short_costs_only_its_own_frame() {
    let (asc, units) = aac(48_000);
    let want = continuous(&asc, 48_000, &units);
    let frames = adts(&asc, &units);
    for k in [0, 10, frames.len() - 1] {
        let mut chunks = frames.clone();
        chunks[k].truncate(frames[k].len() / 2);
        let src = avi(0xFF, 48_000, 2, &[], &chunks);
        assert_eq!(src.info().duration, avi(0xFF, 48_000, 2, &[], &frames).info().duration, "chunk {k}");
        let got = src.audio(0, want[0].len(), 48_000).unwrap().channels;
        let after = ((k + 2) * 1024).min(want[0].len());
        assert!(got.iter().zip(&want).all(|(g, w)| g[..k * 1024] == w[..k * 1024] && g[after..] == w[after..]), "chunk {k}");
    }
}

/// HE-AAC in ADTS frames (signalled by the SBR data in them) packed two to a chunk, or cut into
/// chunks smaller than a header, plays as the same frames one a chunk: each frame lasts 2048
/// samples at the output rate. ffmpeg's AudioToolbox encoder (macOS) makes the frames; the test is
/// skipped without it.
#[test]
fn packed_he_aac_frames_play_at_their_output_rate() {
    let args =
        ["-f", "lavfi", "-i", "sine=frequency=440:duration=1:sample_rate=48000", "-ac", "2", "-c:a", "aac_at", "-profile:a", "4", "-b:a", "48k", "-f", "adts"];
    let Some(path) = crate::tests::fixture_path("he_aac_for_avi.aac", &args) else { return };
    let stream = std::fs::read(path).unwrap();
    let mut frames = Vec::new();
    let mut rest = stream.as_slice();
    while let Some(n) = craft_media::mpegts::frame_bytes(&craft_media::mpegts::Codec::AacAdts, rest) {
        let (frame, after) = rest.split_at(n);
        frames.push(frame.to_vec());
        rest = after;
    }
    let (single, pairs) = (avi(0xFF, 48_000, 2, &[], &frames), avi(0xFF, 48_000, 2, &[], &packed(&frames, 2)));
    let n = frames.len() * 2048;
    assert_eq!(described(&pairs), ("HE-AAC".into(), 48_000, 2));
    assert_eq!((pairs.info().duration, single.info().duration), (Tick::from_rational(n as i64, 1, 48_000), Tick::from_rational(n as i64, 1, 48_000)));
    assert!(pairs.audio(0, n, 48_000).unwrap().channels == single.audio(0, n, 48_000).unwrap().channels);
    // cut every 4 bytes, from the sine's first frame: the encoder's first is near silent, with its
    // SBR data early, while this one's lies past the first eight chunks of the cut
    let (sine, m) = (&frames[1..], (frames.len() - 1) * 2048);
    let whole = avi(0xFF, 48_000, 2, &[], sine);
    let cut = avi(0xFF, 48_000, 2, &[], &sine.concat().chunks(4).map(<[u8]>::to_vec).collect::<Vec<_>>());
    assert_eq!(described(&cut), ("HE-AAC".into(), 48_000, 2), "cut every 4 bytes");
    assert!(cut.audio(0, m, 48_000).unwrap().channels == whole.audio(0, m, 48_000).unwrap().channels, "cut every 4 bytes");
}

/// A stream that cannot be timed without shortening it is listed unsupported and its reads are
/// refused. Raw access units do not say where they end, so chunks the header times as two units or
/// more, or chunks larger than one unit can be, cannot be split into theirs. ADTS frames that would
/// have to be found past the scan limit (here an index listing one chunk over and over, as a
/// hostile file can) are not found. Nor are ADTS frames of several raw data blocks played, which
/// the decoder takes one a packet: they would play silent.
#[test]
fn aac_that_cannot_be_timed_is_refused() {
    let (asc, units) = aac(48_000);
    let mut two_blocks = adts(&asc, &units);
    two_blocks.splice(3..5, [adts_blocks(&asc, &units[3..5])]);
    let one_chunk_listed = |times: usize| {
        let mut b = avi_bytes(0xFF, 48_000, 2, &[], &[adts(&asc, &units).concat()]).to_vec();
        // hide the OpenDML index, so that the AVI 1.0 one is read, and list its first entry `times` times
        let indx = b.windows(4).position(|w| w == b"indx").unwrap();
        b[indx..indx + 4].copy_from_slice(b"JUNK");
        let idx1 = b.windows(4).rposition(|w| w == b"idx1").unwrap();
        let entry = b[idx1 + 8..idx1 + 24].to_vec();
        b.truncate(idx1);
        b.extend_from_slice(b"idx1");
        b.extend_from_slice(&(16 * times as u32).to_le_bytes());
        b.extend(entry.repeat(times));
        let riff = (b.len() - 8) as u32;
        b[4..8].copy_from_slice(&riff.to_le_bytes());
        Arc::<[u8]>::from(b)
    };
    let cases = [
        ("raw, the header timing a chunk as two units", avi_timed(per_chunk(2048), 0xFF, 48_000, 2, &asc, &packed(&units[..pairable(&units)], 2))),
        ("raw, chunks larger than one unit can be", avi_bytes(0xFF, 48_000, 2, &asc, &packed(&units, 8))),
        ("ADTS past the scan limit", one_chunk_listed(64)),
        ("ADTS, a frame of two raw data blocks", avi_bytes(0xFF, 48_000, 2, &[], &two_blocks)),
    ];
    for (case, bytes) in cases {
        let src = AviSource::open("aac.avi", bytes).unwrap();
        assert!(described(&src).0.starts_with("AAC (unsupported"), "{case}: listed {:?}", described(&src));
        assert!(src.audio(0, 4_800, 48_000).is_err(), "{case}");
    }
}

/// A read that starts at a packet whose packet before is still being fetched fails and leaves the
/// fetch for the caller to retry, without disturbing the decoder: the packets after the last one
/// decoded still follow on from it. Once the bytes are there the read plays primed with that
/// packet, as a file read whole does, not the unprimed start the failed read would have made.
#[test]
fn a_packet_waits_for_the_packet_before_it_being_fetched() {
    let (asc, units) = aac(48_000);
    let bytes = avi_bytes(0xFF, 48_000, 2, &asc, &units);
    let whole = AviSource::open("whole.avi", bytes.clone()).unwrap();
    let read = |src: &AviSource, at: i64| src.audio(at * 1024, 1024, 48_000).map(|b| b.channels);
    let file = craft_media::avi::open(&crate::Src(Arc::new(filmcraft_media::reader::MemReader(bytes.clone())))).unwrap();
    let reader = Arc::new(FetchingOnce::new(bytes, file.streams[0].chunks[19].offset));
    let src = AviSource::open_reader("fetching.avi", reader).unwrap();
    assert_eq!(read(&src, 4).unwrap(), read(&whole, 4).unwrap());
    let _ = filmcraft_media::pending::take();
    assert!(read(&src, 20).is_err(), "the packet before is still being fetched");
    assert!(filmcraft_media::pending::take(), "the fetch is left for the caller to retry");
    assert_eq!(read(&src, 6).unwrap(), read(&whole, 6).unwrap(), "the decoder follows on from the last packet decoded");
    assert_eq!(read(&src, 20).unwrap(), read(&whole, 20).unwrap(), "primed with the packet before");
}

/// An AAC stream lasts as long as its access units, a lone one included: 1024 samples each, 2048
/// at HE-AAC's output rate.
#[test]
fn an_aac_stream_lasts_as_long_as_its_access_units() {
    let (asc, units) = aac(48_000);
    for n in [1, 3] {
        let src = avi(0xFF, 48_000, 2, &asc, &units[..n]);
        assert_eq!(src.info().duration, Tick::from_rational(1024 * n as i64, 1, 48_000), "access units: {n}");
    }
    let he = [0x2B, 0x92, 0x08, 0x00];
    let (_, units) = aac(22_050);
    let src = avi(0xFF, 22_050, 2, &he, &units[..1]);
    assert_eq!(src.info().duration, Tick::from_rational(2048, 1, 44_100), "one HE-AAC access unit");
}

/// HE-AAC plays at its output rate, twice its core's, each access unit 2048 samples there.
#[test]
fn he_aac_plays_at_its_output_rate() {
    let (_, units) = aac(22_050);
    // explicit signalling: audio object type 5, 22.05 kHz core, stereo, 44.1 kHz output
    let he = [0x2B, 0x92, 0x08, 0x00];
    let want = continuous(&he, 44_100, &units);
    assert_eq!(want[0].len(), units.len() * 2048);
    for declared in [22_050, 44_100] {
        let src = avi(0xFF, declared, 2, &he, &units);
        assert_eq!(described(&src), ("HE-AAC".into(), 44_100, 2), "header declaring {declared} Hz");
        assert!(src.audio(0, want[0].len(), 44_100).unwrap().channels == want, "header declaring {declared} Hz");
    }
}

/// A stream with no configuration our decoder reads, or with one the format header contradicts,
/// is listed as unsupported rather than decoded with it. ffmpeg writes 7.1 AAC as
/// WAVE_FORMAT_EXTENSIBLE, whose fields read as a 96 kHz, nine-channel configuration ahead of the
/// real one; it may only play as the eight channels at 48 kHz its header declares.
#[test]
fn a_configuration_the_header_does_not_declare_is_not_played() {
    let (_, units) = aac(48_000);
    // wValidBitsPerSample, dwChannelMask (7.1) and the AAC sub-format GUID, then ffmpeg's
    // AudioSpecificConfig for 7.1
    let mut extensible = vec![16, 0, 0x3F, 0x06, 0, 0, 0xFF, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];
    extensible.extend_from_slice(&[0x11, 0xE0, 0x56, 0xE5, 0x00]);
    for (case, tag, extra, channels) in [("no configuration", 0xFF, &[][..], 2), ("WAVE_FORMAT_EXTENSIBLE", 0xFFFE, &extensible[..], 8)] {
        let src = avi(tag, 48_000, channels, extra, &units);
        let (codec, rate, n) = described(&src);
        if codec.contains("unsupported") {
            assert!(src.audio(0, 4_800, 48_000).is_err(), "{case}");
        } else {
            assert_eq!((rate, n), (48_000, u32::from(channels)), "{case}: played as {codec}");
        }
    }
}

/// A chunk the frame scan can't read costs only the ADTS frames in it: the frames packed in the
/// chunks after it play as they do in the whole file, each from its own bytes, the first of them
/// unprimed by the lost frame before it.
#[test]
fn adts_frames_after_a_chunk_that_cannot_be_read_play() {
    let (asc, units) = aac(48_000);
    let chunks = packed(&adts(&asc, &units), 2);
    let bytes = avi_timed(per_chunk(2048), 0xFF, 48_000, 2, &[], &chunks);
    let file = craft_media::avi::open(&crate::Src(Arc::new(filmcraft_media::reader::MemReader(bytes.clone())))).unwrap();
    let want = continuous(&asc, 48_000, &units);
    // past the chunks read to tell how the stream is stored, so the scan is the read that fails
    let k = 10;
    let reader = Arc::new(FetchingOnce::failing(bytes, file.streams[0].chunks[k].offset, || std::io::Error::other("unreadable")));
    let src = AviSource::open_reader("aac.avi", reader).unwrap();
    assert_eq!(described(&src).0, "AAC");
    // the frames after the lost chunk start where its two would have
    let (after, lost) = (2 * (k + 1) * 1024, 2 * 1024);
    let got = src.audio((after - lost) as i64, 4 * 1024, 48_000).unwrap().channels;
    for (g, w) in got.iter().zip(&want) {
        assert!(g[1024..] == w[after + 1024..after + 4 * 1024], "the frames after the lost chunk are not their own");
    }
}

/// A chunk read at open that is still being fetched fails the open, which the media pool retries
/// once the bytes are there, rather than opening the stream without what the chunk holds: the
/// configuration a first ADTS frame names, or how many frames a later chunk holds.
#[test]
fn aac_waits_for_a_chunk_being_fetched() {
    let (asc, units) = aac(48_000);
    let frames = adts(&asc, &units);
    let cases = [
        ("the first chunk", 1, frames[..1].to_vec(), 0),
        ("a later chunk of one frame", units.len(), frames.clone(), 10),
        ("a later chunk of two frames", units.len(), packed(&frames, 2), 10),
    ];
    for (case, n, chunks, k) in cases {
        let bytes = avi_bytes(0xFF, 48_000, 2, &[], &chunks);
        let file = craft_media::avi::open(&crate::Src(Arc::new(filmcraft_media::reader::MemReader(bytes.clone())))).unwrap();
        let reader = Arc::new(FetchingOnce::new(bytes, file.streams[0].chunks[k].offset));
        let _ = filmcraft_media::pending::take();
        assert!(AviSource::open_reader("aac.avi", reader.clone()).is_err(), "{case}: opened while it was being fetched");
        assert!(filmcraft_media::pending::take(), "{case}: the deferred read is left for the caller to retry");
        let src = AviSource::open_reader("aac.avi", reader).unwrap();
        assert_eq!((described(&src).0, src.info().duration), ("AAC".into(), Tick::from_rational(1024 * n as i64, 1, 48_000)), "{case}");
    }
}
