//! MP4 and MOV files cut short (a copy or a download that stopped) against ffmpeg: a track ends
//! at the last sample whose bytes the file holds, as ffmpeg plays it (#5711).

use crate::common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::*;
use filmcraft_media::FrameRequest;

/// ffprobe's decoded video frames of `file`: their presentation times in seconds, in order.
fn ffprobe_frame_times(fp: &Path, file: &Path) -> Vec<f64> {
    let o = Command::new(fp)
        .args(["-v", "quiet", "-select_streams", "v:0", "-show_entries", "frame=pts_time", "-of", "csv=p=0"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .expect("run ffprobe");
    let mut times: Vec<f64> = String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().trim_end_matches(',').parse().ok()).collect();
    times.sort_by(f64::total_cmp);
    times
}

/// How long `x` sounds: from its first sample louder than -40 dBFS to one past its last.
fn sound_length(x: &[f32]) -> usize {
    let loud = |v: &f32| v.abs() > 0.01;
    match (x.iter().position(loud), x.iter().rposition(loud)) {
        (Some(first), Some(last)) => last + 1 - first,
        _ => 0,
    }
}

/// The first 60 % of three four-second files: H.264 and AAC with the index in front, the same
/// as a fragmented MP4, and ProRes with PCM in a MOV. Each plays as far as ffmpeg plays it, the
/// pictures the decoder holds back to reorder B-frames included: every frame up to the clip's
/// duration decodes, there are as many pictures as ffmpeg decodes, the clip ends where ffmpeg's
/// last picture ends, and the sound lasts as long as ffmpeg's, up to the cut.
#[test]
fn a_file_cut_short_plays_up_to_its_last_whole_sample() {
    let (ff, fp) = filmcraft_testkit::require_oracles!();
    let input =
        ["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30000/1001:duration=4", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=44100:duration=4"];
    let cases: [(&str, &[&str]); 3] = [
        ("cut_source_faststart.mp4", &["-c:v", "libx264", "-preset", "veryfast", "-g", "30", "-c:a", "aac", "-movflags", "+faststart"]),
        ("cut_source_fragmented.mp4", &["-c:v", "libx264", "-preset", "veryfast", "-g", "30", "-c:a", "aac", "-movflags", "frag_keyframe+empty_moov"]),
        ("cut_source_prores.mov", &["-c:v", "prores_ks", "-c:a", "pcm_s16le", "-movflags", "+faststart"]),
    ];
    for (name, codecs) in cases {
        let Some(whole) = fixture(&ff, name, &[&input[..], codecs].concat()) else {
            filmcraft_testkit::skip("MP4 cut short", &format!("ffmpeg could not write {name} (libx264?)"));
            continue;
        };
        let data = std::fs::read(&whole).unwrap();
        let cut = dir().join(name.replacen("cut_source_", "cut_", 1));
        let cut = filmcraft_testkit::fixtures::generate(&cut, |tmp| std::fs::write(tmp, &data[..data.len() * 6 / 10]).is_ok()).unwrap();

        let src = filmcraft_codecs::open_bytes(name, bytes(&cut)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let info = src.info().clone();
        let rate = info.video.as_ref().unwrap().frame_rate;
        let whole_duration = filmcraft_codecs::open_bytes(name, bytes(&whole)).unwrap().info().duration;

        // The clip ends where the last picture ffmpeg decodes ends.
        let times = ffprobe_frame_times(&fp, &cut);
        let last = *times.last().unwrap_or_else(|| panic!("{name}: ffprobe decoded no frame"));
        let end = last + rate.frame_duration().seconds();
        assert!(info.duration < whole_duration, "{name}: the cut file lasts {:?}, as long as the whole one", info.duration);
        assert!(
            (info.duration.seconds() - end).abs() < rate.frame_duration().seconds() / 2.0,
            "{name}: lasts {} s, ffmpeg's last picture ends at {end} s",
            info.duration.seconds()
        );

        // Every frame up to the duration decodes, and as many pictures show as ffmpeg decodes.
        let (mut pictures, mut previous) = (0, None);
        let mut frame = 0;
        while rate.tick_of(frame) < info.duration {
            let f = src.video_frame(FrameRequest::full(rate.tick_of(frame))).unwrap_or_else(|e| panic!("{name}: frame {frame}: {e}"));
            let p = planes(&f);
            if previous.as_ref() != Some(&p) {
                pictures += 1;
            }
            previous = Some(p);
            frame += 1;
        }
        assert_eq!(pictures, times.len(), "{name}: pictures shown, against the frames ffmpeg decodes");

        // The sound, read in blocks of one second, lasts as long as ffmpeg's: up to the cut. (The
        // lengths are compared because ffmpeg starts the fragmented file's sound at another time;
        // within two AAC packets, as the decoders may differ at the last one.)
        let a = info.audio().unwrap().sample_rate;
        let mut sound = Vec::new();
        let mut at = 0i64;
        while filmcraft_time::Tick::from_rational(at, 1, i64::from(a)) < info.duration {
            let block = src.audio(at, a as usize, a).unwrap_or_else(|e| panic!("{name}: sound at {at}: {e}"));
            sound.extend_from_slice(&block.channels[0]);
            at += i64::from(a);
        }
        let ours = sound_length(&sound);
        let theirs = sound_length(&ffmpeg_audio_f32(&ff, &cut, &[]));
        assert!(ours.abs_diff(theirs) <= 2048, "{name}: sounds for {ours} samples, ffmpeg's for {theirs}");
    }
}
