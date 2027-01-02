//! AAC in AVI, written with craft-media's AviWriter from our encoder's access units: raw after the
//! AudioSpecificConfig in the format header, one a chunk, or in ADTS frames, one a chunk or packed.
//! Read back, the sound is the access units decoded back to back. MP3 is here for what it shares
//! with ADTS: the scan that finds the frames.

use std::cell::Cell;
use std::io::Cursor;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use craft_media::avi::{AudioSpec, AudioTiming, AviWriter, Chunk, MuxOptions, StreamSpec, WaveFormat};
use craft_media::mpegts::{Codec, frame_bytes};
use filmcraft_media::MediaSource;
use filmcraft_media::reader::{ByteReader, MemReader, SharedReader};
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

/// Where the chunks of AVI `bytes`'s one stream lie.
fn chunks_of(bytes: &Arc<[u8]>) -> Vec<Chunk> {
    let file = craft_media::avi::open(&crate::Src(Arc::new(MemReader(bytes.clone())))).unwrap();
    file.streams[0].chunks.clone()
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

/// The frames of `codec` that `stream` holds back to back.
fn split(codec: &Codec, mut stream: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    while let Some(n) = frame_bytes(codec, stream) {
        let (frame, after) = stream.split_at(n);
        frames.push(frame.to_vec());
        stream = after;
    }
    frames
}

/// A second of a 48 kHz stereo tone as MP3 frames, from craft-audio's encoder.
fn mp3() -> Vec<Vec<u8>> {
    let tone: Vec<f32> = (0..48_000).map(|i| 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin()).collect();
    let mut enc = craft_audio::mp3::Encoder::new(craft_audio::mp3::Config::cbr(48_000, 2, 128)).unwrap();
    split(&Codec::MpegAudio, &[enc.encode(&[&tone, &tone]), enc.flush()].concat())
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
/// with the frames after it one a chunk, a header timing each chunk as one frame. Padding after the
/// end of a cut frame, or damaged bytes after two in a chunk, hide none, nor does a damaged chunk
/// among them whose bytes only look like a header (one naming a reserved rate).
#[test]
fn adts_frames_play_wherever_the_chunks_put_them() {
    let (asc, units) = aac(48_000);
    let frames = adts(&asc, &units);
    let cut_every = |n: usize| -> Vec<Vec<u8>> { frames.concat().chunks(n).map(<[u8]>::to_vec).collect() };
    let (cut, tiny) = (cut_every(1000), cut_every(2));
    // chunks smaller than most frames: only the frame after it shows where each one ends
    let mut cut_short = cut_every(300);
    cut_short.last_mut().unwrap().pop();
    let first_cut = [vec![frames[0][..1].to_vec(), frames[0][1..].to_vec()], frames[1..].to_vec()].concat();
    let after_one_a_chunk = |n: usize, to: usize| [frames[..8].to_vec(), packed(&frames[8..to], n)].concat();
    // an ADTS sync word and a 7-byte frame length, but sampling frequency index 15, which is reserved
    let mut false_header = packed(&frames, 2);
    false_header.insert(3, vec![0xFF, 0xF1, 0xFC, 0x80, 0x00, 0xE0, 0x00]);
    // chunks of two that are no larger than one frame can be, which their size does not tell
    let fit = pairable(&frames);
    let last_two = |before: &[u8]| [frames[..fit - 2].to_vec(), vec![[before, &frames[fit - 2..fit].concat()].concat()]].concat();
    let (start, end) = frames[10].split_at(frames[10].len() / 2);
    let last = frames.len() - 1;
    let (tail_start, tail_end) = frames[last].split_at(frames[last].len() / 2);
    let cut_last = [frames[..last].to_vec(), vec![tail_start.to_vec(), tail_end.to_vec()]].concat();
    let cut_later = [frames[..10].to_vec(), vec![start.to_vec(), end.to_vec()], frames[11..].to_vec()].concat();
    let cut_padded = |k: usize, at: usize, zeros: usize| vec![frames[k][..at].to_vec(), [&frames[k][at..], &vec![0; zeros]].concat()];
    let later_padded = [frames[..10].to_vec(), cut_padded(10, start.len(), 20), frames[11..].to_vec()].concat();
    let after_damage = [frames[..8].to_vec(), vec![[vec![0xA5; 3], frames[8..].concat()].concat()]].concat();
    let layouts: [(&str, AudioTiming, usize, Vec<Vec<u8>>, i64); 18] = [
        ("two a chunk", per_chunk(1024), 4, packed(&frames[..4], 2), 1024),
        ("two a chunk, one in the last", per_chunk(1024), frames.len(), packed(&frames, 2), 9 * 1024),
        (
            "two a chunk, damaged bytes after them",
            per_chunk(1024),
            frames.len(),
            packed(&frames, 2).iter().map(|c| [&c[..], &[0xA5; 3]].concat()).collect(),
            9 * 1024,
        ),
        ("cut every 1000 bytes", per_chunk(1024), frames.len(), cut, 9 * 1024),
        ("cut every 300 bytes, the last frame a byte short", per_chunk(1024), frames.len() - 1, cut_short, 9 * 1024),
        ("cut every 2 bytes, less than a header", per_chunk(1024), frames.len(), tiny, 9 * 1024),
        ("one a chunk, the first cut after its first byte", per_chunk(1024), frames.len(), first_cut, 9 * 1024),
        ("one a chunk, two in the last", per_chunk(1024), fit, last_two(&[]), (fit as i64 - 1) * 1024),
        ("one a chunk, two after damaged bytes in the last", per_chunk(1024), fit, last_two(&[0xA5; 3]), (fit as i64 - 1) * 1024),
        ("one a chunk, a later one cut across two", per_chunk(1024), frames.len(), cut_later, 10 * 1024),
        ("one cut across two chunks after its header, padded", per_chunk(1024), 1, cut_padded(0, 7, 1), 0),
        ("one a chunk, a later one cut across two, padded", per_chunk(1024), frames.len(), later_padded, 10 * 1024),
        ("one a chunk, the last cut across two", per_chunk(1024), frames.len(), cut_last, last as i64 * 1024 - 1024),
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

/// An ADTS chunk whose frame lost its end holds no part of the frames after it: it costs its own
/// samples and the next frame's overlap with them, and every other frame keeps its place. So it is
/// wherever the chunk lies, when its header is cut short too, when the chunk after it is lost as
/// well, and wherever in the next frame its header says it ends. Padding after a frame is no frame,
/// nor is a header left in damaged bytes: a stream of padded frames keeps their places as well.
#[test]
fn a_lost_adts_frame_keeps_its_place() {
    let (asc, units) = aac(48_000);
    let want = continuous(&asc, 48_000, &units);
    let frames = adts(&asc, &units);
    let (n, half) = (frames.len(), |k: usize| frames[k][..frames[k].len() / 2].to_vec());
    // a frame that ends, cut to this, where the frame of the chunk after it does
    let longer = (1..n).find(|&k| frames[k].len() >= frames[k + 1].len() + 9).unwrap();
    let level = frames[longer][..frames[longer].len() - frames[longer + 1].len()].to_vec();
    let missing = frames[10].len() - half(10).len();
    let cases: [(&str, usize, Vec<Vec<u8>>); 13] = [
        ("the first cut", 0, vec![half(0)]),
        ("a later one cut", 10, vec![half(10)]),
        ("the last cut", n - 1, vec![half(n - 1)]),
        ("one cut in its header", 10, vec![frames[10][..5].to_vec()]),
        ("one cut, the next empty", 10, vec![half(10), Vec::new()]),
        ("one cut, the next damaged", 10, vec![half(10), vec![0xA5; 300]]),
        ("one cut, the next all zeros", 10, vec![half(10), vec![0; 300]]),
        ("one cut, the next zeros up to its end", 10, vec![half(10), vec![0; missing]]),
        ("one cut, the next damaged, with zeros at its end and more after", 10, vec![half(10), [vec![0xA5; missing], vec![0; 20], vec![0xA5]].concat()]),
        ("one cut, its end where the next frame's is", longer, vec![level]),
        ("one damaged, with a header left in it", 10, vec![[&[0xA5; 40][..], &half(10)].concat()]),
        ("one large and damaged, with headers left in it", 10, vec![[vec![0xA5; 7000], half(10)].concat().repeat(16)]),
        ("one empty, the next padded", 10, vec![Vec::new(), [&frames[11][..], &[0]].concat()]),
    ];
    // more padding than a header is long, so a search that starts anywhere but after the frame meets the frame's own header
    let padded: Vec<Vec<u8>> = frames.iter().map(|f| [&f[..], &[0; 10]].concat()).collect();
    for ((case, k, lost), others) in cases.iter().flat_map(|c| [(c, &frames), (c, &padded)]) {
        let (k, lost, mut chunks) = (*k, lost.clone(), others.clone());
        let after = ((k + lost.len() + 1) * 1024).min(want[0].len());
        chunks.splice(k..k + lost.len(), lost);
        let src = avi(0xFF, 48_000, 2, &[], &chunks);
        assert_eq!(src.info().duration, avi(0xFF, 48_000, 2, &[], &frames).info().duration, "{case}");
        let got = src.audio(0, want[0].len(), 48_000).unwrap().channels;
        assert!(got.iter().zip(&want).all(|(g, w)| g[..k * 1024] == w[..k * 1024] && g[after..] == w[after..]), "{case}");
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
    let frames = split(&Codec::AacAdts, &std::fs::read(path).unwrap());
    let (single, pairs) = (avi(0xFF, 48_000, 2, &[], &frames), avi(0xFF, 48_000, 2, &[], &packed(&frames, 2)));
    let n = frames.len() * 2048;
    assert_eq!(described(&pairs), ("HE-AAC".into(), 48_000, 2));
    assert_eq!((pairs.info().duration, single.info().duration), (Tick::from_rational(n as i64, 1, 48_000), Tick::from_rational(n as i64, 1, 48_000)));
    assert!(pairs.audio(0, n, 48_000).unwrap().channels == single.audio(0, n, 48_000).unwrap().channels);
    // the SBR data in the frames after a damaged first one counts, in its chunk or in the next ones,
    // also when the damaged header names a length that runs past the starts of those, when the
    // damaged frame lost a byte, or when no chunk after the first starts with a frame
    let mut damaged = frames.clone();
    damaged[0][7..].fill(0xE0);
    let together = avi(0xFF, 48_000, 2, &[], &[damaged.concat()]);
    let apart = avi(0xFF, 48_000, 2, &[], &damaged);
    assert!(together.audio(0, n, 48_000).unwrap().channels == apart.audio(0, n, 48_000).unwrap().channels, "after a damaged first frame");
    let cut_small = avi(0xFF, 48_000, 2, &[], &damaged.concat().chunks(100).map(<[u8]>::to_vec).collect::<Vec<_>>());
    let short = avi(0xFF, 48_000, 2, &[], &[[&damaged[0][..damaged[0].len() - 1], &damaged[1..].concat()].concat()]);
    damaged[0][4] = 0xFF;
    let long = avi(0xFF, 48_000, 2, &[], &damaged);
    let cases = [
        ("in its chunk", together),
        ("in the next chunks", apart),
        ("in chunks it claims", long),
        ("cut every 100 bytes", cut_small),
        ("a byte short, in its chunk", short),
    ];
    for (case, src) in cases {
        assert_eq!(described(&src), ("HE-AAC".into(), 48_000, 2), "after a damaged first frame, {case}");
    }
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
    let mut padded_blocks = two_blocks.clone();
    padded_blocks[3].push(0);
    let all_blocks: Vec<Vec<u8>> = units[..pairable(&units)].as_chunks::<2>().0.iter().map(|u| adts_blocks(&asc, u)).collect();
    let last_chunk_listed = |chunks: &[Vec<u8>], times: usize| {
        let mut b = avi_bytes(0xFF, 48_000, 2, &[], chunks).to_vec();
        // hide the OpenDML index, so that the AVI 1.0 one is read, and list its last entry `times` times
        let indx = b.windows(4).position(|w| w == b"indx").unwrap();
        b[indx..indx + 4].copy_from_slice(b"JUNK");
        let idx1 = b.windows(4).rposition(|w| w == b"idx1").unwrap();
        let end = idx1 + 8 + 16 * chunks.len();
        let entries = [b[idx1 + 8..end - 16].to_vec(), b[end - 16..end].repeat(times)].concat();
        b.truncate(idx1);
        b.extend_from_slice(b"idx1");
        b.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        b.extend(entries);
        let riff = (b.len() - 8) as u32;
        b[4..8].copy_from_slice(&riff.to_le_bytes());
        Arc::<[u8]>::from(b)
    };
    // a chunk of two frames, listed as often as the scan limit allows for its frames alone
    let pair = packed(&adts(&asc, &units[..2]), 2);
    let listed = |times: usize| last_chunk_listed(&pair, times);
    let most = (1..).take_while(|&n| n * pair[0].len() <= 4 * listed(n).len()).last().unwrap();
    let cases = [
        ("raw, the header timing a chunk as two units", avi_timed(per_chunk(2048), 0xFF, 48_000, 2, &asc, &packed(&units[..pairable(&units)], 2))),
        ("raw, chunks larger than one unit can be", avi_bytes(0xFF, 48_000, 2, &asc, &packed(&units, 8))),
        ("ADTS past the scan limit", last_chunk_listed(&[adts(&asc, &units).concat()], 64)),
        ("ADTS, the headers and then the frames past the scan limit", listed(most)),
        ("ADTS, damaged chunks past the scan limit", last_chunk_listed(&[adts(&asc, &units[..1]).remove(0), vec![0; 1 << 16]], 64)),
        ("ADTS, a frame of two raw data blocks", avi_bytes(0xFF, 48_000, 2, &[], &two_blocks)),
        ("ADTS, a frame of two raw data blocks, padded", avi_bytes(0xFF, 48_000, 2, &[], &padded_blocks)),
        ("ADTS after a configuration, every frame of two raw data blocks", avi_bytes(0xFF, 48_000, 2, &asc, &all_blocks)),
    ];
    for (case, bytes) in cases {
        let src = AviSource::open("aac.avi", bytes).unwrap();
        assert!(described(&src).0.starts_with("AAC (unsupported"), "{case}: listed {:?}", described(&src));
        assert!(src.audio(0, 4_800, 48_000).is_err(), "{case}");
    }
}

/// A reader that counts what is read of a file: a KiB for every read, and its bytes.
struct Counted(MemReader, AtomicU64);

impl ByteReader for Counted {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.1.fetch_add(1024 + buf.len() as u64, Ordering::Relaxed);
        self.0.read_at(offset, buf)
    }
}

/// What opening AVI `bytes` reads, as [`Counted`] counts it.
fn open_cost(bytes: &Arc<[u8]>) -> u64 {
    let reader = Arc::new(Counted(MemReader(bytes.clone()), AtomicU64::new(0)));
    AviSource::open_reader("aac.avi", reader.clone()).unwrap();
    reader.1.load(Ordering::Relaxed)
}

/// Looking for the end of every frame that a hostile chunk's bytes look like stays within a few
/// times the file: a chunk of nothing but headers, each naming an end elsewhere in it, and one of
/// headers whose ends lie in a long run of zeros, which each has to be read through.
#[test]
fn a_chunk_full_of_headers_costs_no_more_than_the_scan_limit() {
    let (asc, units) = aac(48_000);
    let frame = adts(&asc, &units[..1]).remove(0);
    // an ADTS header that names a frame of 1000 bytes
    let header = &adts(&asc, &[vec![0; 993]])[0][..7];
    let after = |headers: usize, rest: &[u8]| [&[0][..], &header.repeat(headers), rest].concat();
    let zeros = [vec![0; 1 << 16], vec![1]].concat();
    for (case, chunk) in [("headers", after(9000, &[])), ("headers, then zeros", after(64, &zeros))] {
        let bytes = avi_bytes(0xFF, 48_000, 2, &[], &[frame.clone(), chunk]);
        let (cost, len) = (open_cost(&bytes), bytes.len() as u64);
        assert!(cost < 8 * len, "{case}: {cost} for a file of {len} bytes");
    }
}

/// Reading every chunk's header and looking for frames in the chunks share one limit: a stream that
/// needs both needs what the headers alone take and the bytes searched besides. Below what the
/// headers take, no chunk is read.
#[test]
fn chunk_headers_and_the_search_for_frames_share_the_scan_limit() {
    let (asc, units) = aac(48_000);
    let frames = adts(&asc, &units);
    let padding = 50;
    let padded: Vec<Vec<u8>> = frames.iter().map(|f| [&f[..], &vec![0; padding]].concat()).collect();
    // the least limit that settles how the frames of `chunks` lie, and what is read just below it
    let least = |chunks: &[Vec<u8>]| {
        let bytes = avi_bytes(0xFF, 48_000, 2, &[], chunks);
        let reader = Arc::new(Counted(MemReader(bytes), AtomicU64::new(0)));
        let src = crate::Src(reader.clone());
        let file = craft_media::avi::open(&src).unwrap();
        let settles = |limit: u64| crate::avi::one_adts_frame_a_chunk(&file, &src, 0, &file.streams[0], &Cell::new(limit)).unwrap() == Some(true);
        let (mut below, mut enough) = (0, 1 << 30);
        assert!(!settles(below) && settles(enough));
        while enough - below > 1 {
            let limit = (below + enough) / 2;
            *(if settles(limit) { &mut enough } else { &mut below }) = limit;
        }
        reader.1.store(0, Ordering::Relaxed);
        assert!(!settles(below));
        (enough, reader.1.load(Ordering::Relaxed))
    };
    let (headers, read) = least(&frames);
    assert_eq!(read, 0, "chunks read below the limit their headers need");
    let (both, _) = least(&padded);
    assert!(both >= headers + (padding * frames.len()) as u64, "{both} for headers and search, {headers} for headers");
}

/// Chunks smaller than a header, which a hostile file can list by the million, are read a time or
/// two each, not once more for every chunk whose header would run on into them.
#[test]
fn chunks_smaller_than_a_header_are_not_read_over_and_over() {
    let (asc, units) = aac(48_000);
    let n = 3000;
    let chunks = [adts(&asc, &units[..1]), vec![vec![1]; n]].concat();
    let reads = open_cost(&avi_bytes(0xFF, 48_000, 2, &[], &chunks)) / 1024;
    assert!(reads < 4 * n as u64, "{reads} reads for {n} chunks");
}

/// A read that starts at a packet whose packet before is still being fetched fails and leaves the
/// fetch for the caller to retry. The next read, wherever it is, starts primed with the packet before
/// it, and once the bytes are there so does this one: both play as in a file read whole, not from
/// the unprimed start the failed read would have made.
#[test]
fn a_packet_waits_for_the_packet_before_it_being_fetched() {
    let (asc, units) = aac(48_000);
    let bytes = avi_bytes(0xFF, 48_000, 2, &asc, &units);
    let whole = AviSource::open("whole.avi", bytes.clone()).unwrap();
    let read = |src: &AviSource, at: i64| src.audio(at * 1024, 1024, 48_000).map(|b| b.channels);
    let reader = Arc::new(FetchingOnce::new(bytes.clone(), chunks_of(&bytes)[19].offset));
    let src = AviSource::open_reader("fetching.avi", reader).unwrap();
    assert_eq!(read(&src, 4).unwrap(), read(&whole, 4).unwrap());
    let _ = filmcraft_media::pending::take();
    assert!(read(&src, 20).is_err(), "the packet before is still being fetched");
    assert!(filmcraft_media::pending::take(), "the fetch is left for the caller to retry");
    assert_eq!(read(&src, 6).unwrap(), read(&whole, 6).unwrap(), "a read elsewhere is primed anew after the failed one");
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

/// A start delay that leaves the last access unit no room below the largest sample position, as a
/// damaged or hostile stream header can name, does not wrap the stream's length around.
#[test]
fn a_start_delay_at_the_largest_position_does_not_wrap() {
    let (asc, units) = aac(48_000);
    let bytes = avi_bytes(0xFF, 48_000, 2, &[], &adts(&asc, &units));
    let mut late = bytes.to_vec();
    let strh = late.windows(4).position(|w| w == b"strh").unwrap() + 8;
    // dwScale, dwRate and dwStart: 7808 samples at 48 kHz below 2^63
    for (at, v) in [(20, 3_397_160_407u32), (24, 1), (28, 56_563)] {
        late[strh + at..strh + at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let open = |b: Arc<[u8]>| AviSource::open("aac.avi", b).unwrap().info().duration;
    assert!(open(late.into()) > open(bytes));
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

/// A reader of a file of which one part can't be read: a read of any of it fails with `error`.
struct Unreadable {
    bytes: Arc<[u8]>,
    part: Range<u64>,
    error: fn() -> std::io::Error,
}

impl ByteReader for Unreadable {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if offset < self.part.end && self.part.start < offset + buf.len() as u64 {
            return Err((self.error)());
        }
        MemReader(self.bytes.clone()).read_at(offset, buf)
    }
}

impl Unreadable {
    /// AVI `bytes` without chunk `k` of its one stream, from the byte at `from` in it.
    fn chunk(bytes: &Arc<[u8]>, k: usize, from: u64, error: fn() -> std::io::Error) -> Self {
        let c = chunks_of(bytes)[k];
        Self { bytes: bytes.clone(), part: c.offset + from..c.offset + u64::from(c.size), error }
    }
}

fn damaged() -> std::io::Error {
    std::io::Error::other("unreadable")
}

/// A chunk that can't be read costs only the ADTS frames in it: the frames packed in the chunks
/// after it play as they do in the whole file, each from its own bytes, the first of them unprimed
/// by the lost frame before it.
#[test]
fn adts_frames_after_a_chunk_that_cannot_be_read_play() {
    let (asc, units) = aac(48_000);
    let want = continuous(&asc, 48_000, &units);
    let bytes = avi_timed(per_chunk(2048), 0xFF, 48_000, 2, &[], &packed(&adts(&asc, &units), 2));
    // past the chunks read to tell how the stream is stored
    let k = 10;
    let src = AviSource::open_reader("aac.avi", Arc::new(Unreadable::chunk(&bytes, k, 0, damaged))).unwrap();
    assert_eq!(described(&src).0, "AAC");
    // the frames after the lost chunk start where its two would have
    let (after, lost) = (2 * (k + 1) * 1024, 2 * 1024);
    let got = src.audio((after - lost) as i64, 4 * 1024, 48_000).unwrap().channels;
    for (g, w) in got.iter().zip(&want) {
        assert!(g[1024..] == w[after + 1024..after + 4 * 1024], "the frames after the lost chunk are not their own");
    }
}

/// MP3, whose frames the ADTS scan finds too, neither waits for a chunk at open nor is refused for
/// one: with a chunk still being fetched in a file too large to be kept, or one that can't be read,
/// it opens as MP3, and the frames around the missing one play in their time.
#[test]
fn mp3_opens_without_a_missing_chunk_and_keeps_its_time() {
    let bytes = avi_bytes(0x55, 48_000, 2, &[], &mp3());
    let whole = AviSource::open("whole.avi", bytes.clone()).unwrap();
    // past the bytes the scan reads before it looks for a frame
    let k = 20;
    let readers: [(&str, SharedReader); 2] = [
        ("still being fetched", Arc::new(LargeFile(FetchingOnce::new(bytes.clone(), chunks_of(&bytes)[k].offset)))),
        ("unreadable", Arc::new(Unreadable::chunk(&bytes, k, 0, damaged))),
    ];
    for (case, reader) in readers {
        let src = AviSource::open_reader("mp3.avi", reader).unwrap();
        assert_eq!(described(&src), ("MP3".into(), 48_000, 2), "{case}");
        // up to the frame before it, and from the first that borrows no bytes from it or from one that did
        for (from, to) in [(0, k - 1), (k + 5, 2 * k)] {
            let read = |src: &AviSource| src.audio(from as i64 * 1152, (to - from) * 1152, 48_000).unwrap().channels;
            assert!(read(&src) == read(&whole), "{case}: frames {from} to {to}");
        }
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
        let reader = Arc::new(FetchingOnce::new(bytes.clone(), chunks_of(&bytes)[k].offset));
        let _ = filmcraft_media::pending::take();
        assert!(AviSource::open_reader("aac.avi", reader.clone()).is_err(), "{case}: opened while it was being fetched");
        assert!(filmcraft_media::pending::take(), "{case}: the deferred read is left for the caller to retry");
        let src = AviSource::open_reader("aac.avi", reader).unwrap();
        assert_eq!((described(&src).0, src.info().duration), ("AAC".into(), Tick::from_rational(1024 * n as i64, 1, 48_000)), "{case}");
    }
}

/// A reader of a file larger than its fetched bytes can be kept, as the web app reads one.
struct LargeFile<R>(R);

impl<R: ByteReader> ByteReader for LargeFile<R> {
    fn len(&self) -> u64 {
        self.0.len() + (1 << 30)
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

/// An open does not wait for every ADTS chunk of a file too large to be kept while it is fetched,
/// which would never end: the file opens, its sound listed unsupported and refused, not timed by
/// the chunks that were there, whether a chunk's header is missing or bytes the search for its frames
/// comes to later. Nothing is left pending, as nothing is retried.
#[test]
fn a_large_file_still_being_fetched_opens_with_its_adts_sound_refused() {
    let (asc, units) = aac(48_000);
    let frames = adts(&asc, &units);
    let cases = [("one a chunk", frames.clone(), 0), ("two a chunk", packed(&frames, 2), 0), ("two a chunk, the header there", packed(&frames, 2), 20)];
    for (case, chunks, from) in cases {
        let bytes = avi_bytes(0xFF, 48_000, 2, &[], &chunks);
        let _ = filmcraft_media::pending::take();
        let reader = LargeFile(Unreadable::chunk(&bytes, 10, from, filmcraft_media::pending::would_block));
        let src = AviSource::open_reader("aac.avi", Arc::new(reader)).unwrap();
        assert!(!filmcraft_media::pending::take(), "{case}: left pending");
        assert!(described(&src).0.starts_with("AAC (unsupported"), "{case}: listed {:?}", described(&src));
        assert!(src.audio(0, 4_800, 48_000).is_err(), "{case}");
    }
}
