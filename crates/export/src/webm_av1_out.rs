//! WebM (AV1 video + Opus audio) exporter using `craft_video::av1::Encoder`,
//! `craft_audio::opus::Encoder`, and `craft_media::matroska::MkvWriter`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use craft_audio::opus::Encoder as OpusEncoder;
use craft_media::matroska::{LacingMode, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use craft_video::av1::{Encoder as Av1Encoder, EncoderConfig as Av1Config, Frame as Av1Frame, RateControl as Av1RateControl};
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, TimeRange};
use rayon::prelude::*;

use super::audio_out::{AudioOut, interleave};
use super::convert::rgba_to_yuv420_8;
use super::output::Out;
use super::pipeline::Pipeline;
use super::{BitrateMode, ExportError, ExportSettings, Progress, Result, frame_span};

const OPUS_RATE: u32 = 48_000;
const OPUS_FRAME_SAMPLES: usize = 960; // 20 ms at 48 kHz

pub(crate) struct WebmAv1Job<'a> {
    pub(crate) project: Arc<Project>,
    pub(crate) seq: ItemId,
    pub(crate) range: TimeRange,
    pub(crate) settings: &'a ExportSettings,
    pub(crate) sources: &'a dyn SourceProvider,
    pub(crate) progress: &'a Progress,
    pub(crate) cancelled: &'a dyn Fn() -> bool,
    pub(crate) batch: i64,
}

pub(crate) fn export_webm_av1(job: WebmAv1Job<'_>) -> Result<(u64, u64)> {
    let WebmAv1Job { project, seq, range, settings, sources, progress, cancelled, batch } = job;
    let pipe = Pipeline::new(project.clone(), seq, settings, false)?;
    let batch = pipe.render_batch_limit(batch);
    let (f0, f1) = frame_span(pipe.rate, range);
    let count = (f1 - f0) as u64;
    let (w, h) = (pipe.w, pipe.h);
    let rate = pipe.rate;
    let frame_ns = frame_duration_ns(rate);

    if !settings.part_of_batch {
        progress.total.store(count, Ordering::Relaxed);
        progress.set_status(format!("Exporting {count} frames ({})", settings.format.label()));
    }

    let mut av1_cfg = Av1Config::new(w, h, rate.num.max(1) as u32, rate.den.max(1) as u32);
    av1_cfg.bit_depth = 8;
    if let Some(kd) = settings.keyframe_distance.filter(|&k| k > 0) {
        av1_cfg.keyint = kd;
    }
    av1_cfg.rate = match settings.bitrate_mode {
        BitrateMode::Cbr | BitrateMode::Vbr1Pass => Av1RateControl::Bitrate { kbps: settings.bitrate_kbps.max(50) },
        BitrateMode::Crf => Av1RateControl::ConstantQ(settings.crf.round().clamp(0.0, 63.0) as u8),
        BitrateMode::Vbr2Pass => return Err(ExportError::Unsupported("WebM (AV1) does not support 2-pass VBR".into())),
        BitrateMode::Cqp => return Err(ExportError::Unsupported("WebM (AV1) does not support CQP".into())),
    };
    let mut av1 = Av1Encoder::new(av1_cfg).map_err(|e| ExportError::Encode(format!("av1 init: {e}")))?;

    let mut audio_out = if settings.include_audio {
        if settings.audio.channels > 2 {
            return Err(ExportError::Unsupported("WebM Opus supports mono or stereo audio only".into()));
        }
        let mut audio_settings = settings.clone();
        audio_settings.audio.sample_rate = Some(OPUS_RATE);
        let out = AudioOut::new(project, seq, &audio_settings, range)?;
        if out.remaining() > 0 {
            let mut out = out;
            let cancelled = || progress.cancel.load(Ordering::Relaxed);
            out.measure(&audio_settings, sources, &cancelled)?;
            *progress.loudness.lock().unwrap_or_else(|e| e.into_inner()) = out.loudness;
            Some(out)
        } else {
            None
        }
    } else {
        None
    };

    let opus_channels = audio_out.as_ref().map_or(2u8, |a| if a.channels == 1 { 1 } else { 2 });
    let bitrate_bps = (settings.audio.bitrate_kbps.clamp(6, 510)) * 1000;
    let mut opus = if audio_out.is_some() {
        Some(OpusEncoder::new(opus_channels, bitrate_bps).map_err(|e| ExportError::Encode(format!("opus init: {e}")))?)
    } else {
        None
    };

    let mut tracks = Vec::with_capacity(2);
    let mut vspec = TrackSpec::new(TrackKind::Video, "V_AV1");
    vspec.codec_private = av1.av1c();
    vspec.video_size = Some((w, h));
    vspec.default_duration_ns = Some(frame_ns);
    tracks.push(vspec);

    if let Some(enc) = &opus {
        let mut aspec = TrackSpec::new(TrackKind::Audio, "A_OPUS");
        aspec.codec_private = enc.opus_head();
        aspec.default_duration_ns = Some(20_000_000);
        aspec.audio = Some((OPUS_RATE as f64, u64::from(opus_channels), None));
        aspec.codec_delay_ns = u64::from(enc.pre_skip()) * 1_000_000_000 / u64::from(OPUS_RATE);
        aspec.seek_pre_roll_ns = 80_000_000;
        tracks.push(aspec);
    }

    let out = Out::create(settings)?;
    let opts = MuxOptions {
        doc_type: "webm".to_string(),
        timestamp_scale: 1_000_000,
        cluster_duration_ns: 2_000_000_000,
        lacing: LacingMode::None,
        max_lace_frames: 1,
        title: None,
        writing_app: "FilmCraft".to_string(),
    };
    let mut writer = MkvWriter::new(out, tracks, opts).map_err(|e| ExportError::Encode(format!("webm header: {e}")))?;

    let mut pcm_buf: Vec<f32> = Vec::new();
    let mut audio_samples_written: u64 = 0;
    let ch = usize::from(opus_channels);
    let (wu, hu) = (w as usize, h as usize);
    let uv_stride = wu.div_ceil(2);

    let mut done = 0u64;
    let mut idx = f0;
    while idx < f1 {
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        let end = (idx + batch).min(f1);
        let yuv_frames: Vec<(Vec<u16>, Vec<u16>, Vec<u16>)> = (idx..end)
            .into_par_iter()
            .map(|fi| {
                let (rgba, _) = pipe.frame(fi, sources);
                let (mut y8, mut u8p, mut v8p) = (Vec::new(), Vec::new(), Vec::new());
                rgba_to_yuv420_8(&rgba, wu, hu, &mut y8, &mut u8p, &mut v8p);
                let y16 = y8.into_iter().map(u16::from).collect();
                let u16p = u8p.into_iter().map(u16::from).collect();
                let v16p = v8p.into_iter().map(u16::from).collect();
                (y16, u16p, v16p)
            })
            .collect();

        for (offset, (y, u, v)) in yuv_frames.into_iter().enumerate() {
            let f = idx + offset as i64;
            let pts_ns = ((f - f0) as u128 * u128::from(frame_ns)) as i64;
            let frame = Av1Frame { y: &y, u: &u, v: &v, y_stride: wu, uv_stride };
            let pkt = av1.encode(&frame).map_err(|e| ExportError::Encode(format!("av1 encode: {e}")))?;
            writer.write_frame(0, pts_ns, pkt.keyframe, &pkt.data, None).map_err(|e| ExportError::Encode(format!("webm write video: {e}")))?;
        }

        if let (Some(a), Some(enc)) = (audio_out.as_mut(), opus.as_mut()) {
            let video_end_ns = ((end - f0) as u128 * u128::from(frame_ns)) as u64;
            let target_samples = (u128::from(video_end_ns) * u128::from(OPUS_RATE) / 1_000_000_000) as u64;
            loop {
                if cancelled() {
                    return Err(ExportError::Cancelled);
                }
                let pulled_so_far = audio_samples_written + (pcm_buf.len() / ch) as u64;
                let chunk = target_samples.saturating_sub(pulled_so_far).min(a.remaining()).min((OPUS_FRAME_SAMPLES * 4) as u64);
                if chunk == 0 {
                    break;
                }
                let Some(planar) = a.pull(a.out.saturating_add(chunk as i64), sources) else {
                    break;
                };
                let mixed = interleave(&planar);
                pcm_buf.extend_from_slice(&mixed);
                let frame_floats = OPUS_FRAME_SAMPLES * ch;
                while pcm_buf.len() >= frame_floats {
                    let pkt = enc.encode_float(&pcm_buf[..frame_floats]).map_err(|e| ExportError::Encode(format!("opus encode: {e}")))?;
                    let pts_ns = (audio_samples_written * 1_000_000_000 / u64::from(OPUS_RATE)) as i64;
                    writer.write_frame(1, pts_ns, true, &pkt, None).map_err(|e| ExportError::Encode(format!("webm write audio: {e}")))?;
                    pcm_buf.drain(..frame_floats);
                    audio_samples_written += OPUS_FRAME_SAMPLES as u64;
                }
            }
        }

        done += (end - idx) as u64;
        if !settings.part_of_batch {
            progress.done.store(done, Ordering::Relaxed);
        }
        idx = end;
    }

    if let (Some(a), Some(enc)) = (audio_out.as_mut(), opus.as_mut()) {
        while a.remaining() > 0 {
            let chunk = ((OPUS_FRAME_SAMPLES * 4) as u64).min(a.remaining());
            let Some(planar) = a.pull(a.out.saturating_add(chunk as i64), sources) else {
                break;
            };
            pcm_buf.extend_from_slice(&interleave(&planar));
            let frame_floats = OPUS_FRAME_SAMPLES * ch;
            while pcm_buf.len() >= frame_floats {
                let pkt = enc.encode_float(&pcm_buf[..frame_floats]).map_err(|e| ExportError::Encode(format!("opus encode: {e}")))?;
                let pts_ns = (audio_samples_written * 1_000_000_000 / u64::from(OPUS_RATE)) as i64;
                writer.write_frame(1, pts_ns, true, &pkt, None).map_err(|e| ExportError::Encode(format!("webm write audio: {e}")))?;
                pcm_buf.drain(..frame_floats);
                audio_samples_written += OPUS_FRAME_SAMPLES as u64;
            }
        }
        if !pcm_buf.is_empty() {
            let frame_floats = OPUS_FRAME_SAMPLES * ch;
            pcm_buf.resize(frame_floats, 0.0);
            let pkt = enc.encode_float(&pcm_buf[..frame_floats]).map_err(|e| ExportError::Encode(format!("opus flush: {e}")))?;
            let pts_ns = (audio_samples_written * 1_000_000_000 / u64::from(OPUS_RATE)) as i64;
            writer.write_frame(1, pts_ns, true, &pkt, None).map_err(|e| ExportError::Encode(format!("webm write audio tail: {e}")))?;
        }
    }

    let out = writer.finish().map_err(|e| ExportError::Encode(format!("webm finish: {e}")))?;
    let bytes = out.finish(settings)?;
    if settings.part_of_batch {
        progress.done.fetch_add(count, Ordering::Relaxed);
    }
    Ok((bytes, count))
}

fn frame_duration_ns(rate: FrameRate) -> u64 {
    let num = rate.num.max(1) as u64;
    let den = rate.den.max(1) as u64;
    (1_000_000_000u128 * u128::from(den) / u128::from(num)) as u64
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use craft_media::matroska::open;
    use filmcraft_project::{ItemId, Project, SequenceSettings};
    use filmcraft_render::SourceProvider;
    use filmcraft_time::{FrameRate, Tick, TimeRange};

    use crate::{ExportSettings, Format, Progress, export};

    struct NoSources;
    impl SourceProvider for NoSources {
        fn source(&self, _: ItemId) -> Option<Arc<dyn filmcraft_media::MediaSource>> {
            None
        }
    }

    #[test]
    fn av1_webm_export_produces_valid_ebml_with_av1_track() {
        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 0, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_av1_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::WebmAv1,
            path: path.to_string_lossy().into_owned(),
            include_audio: false,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(3))),
            ..Default::default()
        };

        let progress = Progress::default();
        let report = export(&project, seq_id, &settings, &NoSources, &progress).expect("export webm av1");
        assert!(report.bytes > 0);
        assert_eq!(report.frames, 3);

        let bytes = std::fs::read(&path).expect("read webm");
        assert!(bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]), "missing EBML header");

        let file = std::fs::File::open(&path).expect("open webm");
        let mkv = open(file).expect("demux webm");
        let vtrack = mkv.tracks.iter().find(|t| t.codec_id == "V_AV1").expect("missing V_AV1 track");
        assert!(!vtrack.codec_private.is_empty(), "missing av1C CodecPrivate");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn av1_webm_export_with_audio_produces_av1_and_opus_tracks() {
        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 1, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_av1_audio_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::WebmAv1,
            path: path.to_string_lossy().into_owned(),
            include_audio: true,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(3))),
            ..Default::default()
        };

        let progress = Progress::default();
        let report = export(&project, seq_id, &settings, &NoSources, &progress).expect("export webm av1 with audio");
        assert!(report.bytes > 0);
        assert_eq!(report.frames, 3);

        let file = std::fs::File::open(&path).expect("open webm");
        let mkv = open(file).expect("demux webm");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "V_AV1"), "missing V_AV1 track");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "A_OPUS"), "missing A_OPUS track");

        let _ = std::fs::remove_file(&path);
    }
}
