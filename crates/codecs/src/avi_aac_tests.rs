//! AAC in AVI, written with craft-media's AviWriter from our encoder's access units, one a chunk:
//! raw after the AudioSpecificConfig in the format header, or in ADTS frames. Read back, the sound
//! is the access units decoded back to back.

use std::io::Cursor;
use std::sync::Arc;

use craft_media::avi::{AudioSpec, AudioTiming, AviWriter, MuxOptions, StreamSpec, WaveFormat};
use filmcraft_media::MediaSource;
use filmcraft_time::Tick;

use crate::AviSource;
use crate::audio_timing_tests::{aac, continuous};
use crate::tests::FetchingOnce;

/// An audio-only AVI of `chunks` whose format header has tag `tag`, declares `rate` and `channels`,
/// and carries `extra` after it.
fn avi_bytes(tag: u16, rate: u32, channels: u16, extra: &[u8], chunks: &[Vec<u8>]) -> Arc<[u8]> {
    let format =
        WaveFormat { format_tag: tag, channels, sample_rate: rate, avg_bytes_per_sec: 20_000, block_align: 1, bits_per_sample: 16, extra: extra.to_vec() };
    let spec = AudioSpec { format, timing: AudioTiming::Packets { samples_per_packet: 1024 }, name: None };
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

/// A first chunk still being fetched fails the open, which the media pool retries once the bytes
/// are there, rather than opening the stream without the configuration its ADTS header names.
#[test]
fn aac_waits_for_a_first_chunk_being_fetched() {
    let (asc, units) = aac(48_000);
    let bytes = avi_bytes(0xFF, 48_000, 2, &[], &adts(&asc, &units[..1]));
    let file = craft_media::avi::open(&crate::Src(Arc::new(filmcraft_media::reader::MemReader(bytes.clone())))).unwrap();
    let reader = Arc::new(FetchingOnce::new(bytes, file.streams[0].chunks[0].offset));
    let _ = filmcraft_media::pending::take();
    assert!(AviSource::open_reader("aac.avi", reader.clone()).is_err(), "opened while its first chunk was being fetched");
    assert!(filmcraft_media::pending::take(), "the deferred read is left for the caller to retry");
    assert_eq!(described(&AviSource::open_reader("aac.avi", reader).unwrap()).0, "AAC");
}
