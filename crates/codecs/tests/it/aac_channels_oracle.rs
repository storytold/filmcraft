//! Multichannel AAC in MP4 against ffmpeg (#922). The AudioSpecificConfig's channel configuration
//! is an index into ISO/IEC 14496-3 Table 1.19 (with Amd 4), not a channel count: 7 and 12 are
//! both 7.1 (eight channels) and 11 is 6.1 (seven). Each channel carries its own tone, so a
//! dropped or swapped channel shows up against ffmpeg's decode.

use crate::common;

use std::io::Cursor;

use common::*;
use filmcraft_isobmff::{Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

const RATE: u32 = 48_000;

/// A one-second AAC MP4 of `layout` (`n` channels), channel `i` a tone of 200 + 100·i Hz, except
/// the LFE (fourth in all these layouts) at 60 Hz: AAC band-limits it.
fn tones(ff: &std::path::Path, name: &str, layout: &str, n: usize) -> Option<std::path::PathBuf> {
    let mut graph: String =
        (0..n).map(|i| format!("sine=frequency={}:sample_rate={RATE}:duration=1[a{i}];", if i == 3 { 60 } else { 200 + 100 * i })).collect();
    graph.extend((0..n).map(|i| format!("[a{i}]")));
    graph.push_str(&format!("join=inputs={n}:channel_layout={layout}[out]"));
    fixture(ff, name, &["-filter_complex", &graph, "-map", "[out]", "-c:a", "aac", "-b:a", "512k"])
}

/// The AAC access units of `path`'s audio track, rewrapped in a new MP4 whose AudioSpecificConfig
/// says `channel_config` (AAC LC, 48 kHz), keeping each sample's duration and the priming edit.
fn rewrap(path: &std::path::Path, name: &str, channel_config: u8, channels: u32) -> std::path::PathBuf {
    let data = bytes(path);
    let file = filmcraft_isobmff::open(&data).unwrap();
    let track = file.tracks.iter().find(|t| t.kind == filmcraft_isobmff::TrackKind::Audio).unwrap();
    // object type 2, rate index 3 (48 kHz), then the configuration
    let asc = (((2u16 << 11) | (3 << 7) | ((channel_config as u16) << 3)).to_be_bytes()).to_vec();
    let mut mux = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let id = mux.add_track(TrackConfig::new(SampleEntry::aac(asc, channels, RATE), RATE)).unwrap();
    for s in &track.samples {
        let au = &data[s.offset as usize..s.offset as usize + s.size as usize];
        mux.write_sample(id, WriteSample { data: au, duration: s.duration, composition_offset: 0, is_sync: true }).unwrap();
    }
    let out = dir().join(name);
    std::fs::write(&out, mux.finish().unwrap().into_inner()).unwrap();
    out
}

/// The channel configuration in the header of an ADTS stream's first frame, which may follow an
/// ID3 tag: all three bits, as the header parser reads them.
fn adts_channel_config(data: &[u8]) -> Option<u8> {
    (0..data.len()).find_map(|at| craft_audio::aac::AdtsHeader::parse(data.get(at..)?).ok()).map(|h| h.channel_config)
}

/// The channel configuration of `path`'s AAC track.
fn channel_config(path: &std::path::Path) -> Option<u8> {
    filmcraft_isobmff::open(bytes(path)).unwrap().tracks.iter().find_map(|t| match &t.entries.first()?.codec {
        filmcraft_isobmff::CodecConfig::Aac(a) => Some(a.channel_config),
        _ => None,
    })
}

/// Our decode of the whole file, channel by channel.
fn ours(path: &std::path::Path, name: &str) -> (u32, Vec<Vec<f32>>) {
    let src = filmcraft_codecs::open_bytes(name, bytes(path)).unwrap();
    let ch = src.info().audio().map(|a| a.channels).unwrap();
    (ch, src.audio(0, RATE as usize * 9 / 10, RATE).unwrap().channels)
}

/// ffmpeg's decode, deinterleaved into `n` channels.
fn theirs(ff: &std::path::Path, path: &std::path::Path, n: usize) -> Vec<Vec<f32>> {
    let all = ffmpeg_audio_f32(ff, path, &[]);
    (0..n).map(|c| all.iter().skip(c).step_by(n).copied().collect()).collect()
}

/// Largest sample difference over the first `len` samples, best over a small lag either way (the
/// two decoders may place the priming differently by a few samples).
fn diff(a: &[f32], b: &[f32]) -> f32 {
    let len = a.len().min(b.len()).saturating_sub(64);
    (0..=32).flat_map(|l| [(l, 0), (0, l)]).map(|(x, y)| (32..len).map(|i| (a[i + x] - b[i + y]).abs()).fold(0.0, f32::max)).fold(f32::MAX, f32::min)
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0, |m, v| m.max(v.abs()))
}

#[test]
fn aac_channel_configurations_report_and_decode_every_channel() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // ffmpeg 8 writes 7.1 as configuration 7 and ffmpeg 9 as 12: the same five elements
    let Some(seven) = tones(&ff, "aac_71.mp4", "7.1", 8) else {
        eprintln!("SKIPPED: this ffmpeg can't encode 7.1 AAC");
        return;
    };
    let asc = channel_config(&seven);
    let twelve = match asc {
        Some(7) => rewrap(&seven, "aac_71_cfg12.mp4", 12, 8),
        Some(12) => seven.clone(),
        other => panic!("ffmpeg wrote 7.1 AAC as configuration {other:?}"),
    };
    let seven = if asc == Some(7) { seven } else { rewrap(&seven, "aac_71_cfg7.mp4", 7, 8) };

    // configuration 7: eight channels reported and returned, the last one too
    let (ch, got) = ours(&seven, "aac_71_cfg7.mp4");
    assert_eq!((ch, got.len()), (8, 8), "configuration 7");
    assert!(got.iter().all(|c| peak(c) > 0.05), "configuration 7: a silent channel");

    // configuration 12 (7.1 back): decoded, in ffmpeg's (and WAV's) L R C LFE Lb Rb Ls Rs order
    let (ch, got) = ours(&twelve, "aac_71_cfg12.mp4");
    assert_eq!((ch, got.len()), (8, 8), "configuration 12");
    let want = theirs(&ff, &twelve, 8);
    for (c, (a, b)) in got.iter().zip(&want).enumerate() {
        let d = diff(a, b);
        println!("configuration 12, channel {c}: peak {:.3}, max |ours - ffmpeg| {d:.5}", peak(a));
        assert!(peak(a) > 0.05 && d < 0.01, "configuration 12, channel {c}: off ffmpeg's decode by {d}");
    }

    // controls: 5.1 (configuration 6) and 6.1 (ffmpeg writes a PCE)
    for (layout, n, name) in [("5.1", 6, "aac_51.mp4"), ("6.1", 7, "aac_61.mp4")] {
        let path = tones(&ff, name, layout, n).unwrap();
        let (ch, got) = ours(&path, name);
        assert_eq!((ch as usize, got.len()), (n, n), "{layout}");
    }
}

/// AAC 5.1 whose program config element is carried in the stream, in MPEG-TS and raw ADTS, where
/// the ADTS header says channel configuration 0, and in LATM's StreamMuxConfig. ffmpeg 8 writes
/// 5.1(side) that way; a later build that writes a plain configuration has nothing to test here.
#[test]
fn aac_program_config_element_in_the_stream_matches_ffmpeg() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let hz = [300, 400, 500, 60, 700, 800];
    let tones: Vec<String> = hz.iter().map(|f| format!("0.25*sin(2*PI*{f}*t)")).collect();
    let graph = format!("aevalsrc={}:s={RATE}:c=5.1(side):d=2", tones.join("|"));
    let Some(m4a) = fixture(&ff, "aac_pce.m4a", &["-f", "lavfi", "-i", &graph, "-c:a", "aac", "-b:a", "384k"]) else {
        eprintln!("SKIPPED: this ffmpeg can't encode 5.1(side) AAC");
        return;
    };
    let input = m4a.to_str().unwrap();
    let copy = |name, format| fixture(&ff, name, &["-i", input, "-c", "copy", "-f", format]).unwrap();
    let adts = copy("aac_pce.aac", "adts");
    if adts_channel_config(&bytes(&adts)) != Some(0) {
        eprintln!("SKIPPED: this ffmpeg writes 5.1(side) AAC with a channel configuration");
        return;
    }
    let latm = fixture(&ff, "aac_pce_latm.ts", &["-i", input, "-c", "copy", "-f", "mpegts", "-mpegts_flags", "latm"]).unwrap();
    for (path, name) in [(copy("aac_pce.ts", "mpegts"), "aac_pce.ts"), (adts, "aac_pce.aac"), (latm, "aac_pce_latm.ts")] {
        let (ch, got) = ours(&path, name);
        assert_eq!((ch, got.len()), (6, 6), "{name}");
        let want = theirs(&ff, &path, 6);
        for (c, (a, b)) in got.iter().zip(&want).enumerate() {
            let d = diff(a, b);
            println!("{name}, channel {c}: peak {:.3}, max |ours - ffmpeg| {d:.5}", peak(a));
            assert!(peak(a) > 0.05 && d < 0.01, "{name}, channel {c}: off ffmpeg's decode by {d}");
        }
    }
}

/// The header check reads all three bits of the channel configuration (configuration 4 is not 0)
/// and finds the header after an ID3 tag.
#[test]
fn the_adts_header_check_reads_the_whole_channel_configuration() {
    let frame = |config: u8| craft_audio::aac::AdtsHeader::write(2, 3, config, 16, 0x7FF).unwrap().to_vec();
    for config in 0..=7 {
        assert_eq!(adts_channel_config(&frame(config)), Some(config));
    }
    let mut tagged = b"ID3".to_vec();
    tagged.extend([4, 0, 0, 0, 0, 0, 10]);
    tagged.extend(b"tenbytes..");
    tagged.extend(frame(4));
    assert_eq!(adts_channel_config(&tagged), Some(4));
    assert_eq!(adts_channel_config(b"not adts"), None);
}

#[test]
fn aac_seven_one_in_latm_reports_and_decodes_every_channel() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(mp4) = tones(&ff, "aac_71_for_latm.mp4", "7.1", 8) else {
        eprintln!("SKIPPED: this ffmpeg can't encode 7.1 AAC");
        return;
    };
    let copy = ["-i", mp4.to_str().unwrap(), "-c:a", "copy", "-f", "mpegts", "-mpegts_flags", "latm"];
    let Some(ts) = fixture(&ff, "aac_71_latm.ts", &copy) else {
        eprintln!("SKIPPED: this ffmpeg can't write AAC in LATM");
        return;
    };
    let (ch, got) = ours(&ts, "aac_71_latm.ts");
    assert_eq!((ch, got.len()), (8, 8), "channels reported and decoded");
    let want = theirs(&ff, &ts, 8);
    // ffmpeg 8 writes configuration 7, whose decoded order stays ours, so that one is matched
    // whatever the order: each of our channels takes a channel of ffmpeg's for itself
    let in_order = channel_config(&mp4) == Some(12);
    let mut unmatched: Vec<&Vec<f32>> = want.iter().collect();
    for (c, a) in got.iter().enumerate() {
        assert!(peak(a) > 0.05, "channel {c} is silent");
        let (k, d) = unmatched.iter().enumerate().map(|(k, b)| (k, diff(a, b))).min_by(|x, y| x.1.total_cmp(&y.1)).unwrap();
        println!("channel {c}: peak {:.3}, max |ours - ffmpeg| {d:.5}", peak(a));
        assert!(d < 0.01, "channel {c}: no channel of ffmpeg's is left that it matches, nearest is off by {d}");
        unmatched.swap_remove(k);
        assert!(!in_order || diff(a, &want[c]) < 0.01, "channel {c}: not in ffmpeg's order");
    }
}
