//! WebM (VP8 video + Opus audio) exporter using `craft_media::matroska::MkvWriter`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use craft_audio::opus::Encoder as OpusEncoder;
use craft_media::matroska::{LacingMode, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use craft_video::vp8::{Vp8Params, encode_rgba};
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, TimeRange};
use rayon::prelude::*;

use super::audio_out::{AudioOut, interleave};
use super::output::Out;
use super::pipeline::Pipeline;
use super::{ExportError, ExportSettings, Progress, Result, frame_span};

const OPUS_RATE: u32 = 48_000;
const OPUS_FRAME_SAMPLES: usize = 960; // 20 ms at 48 kHz

pub(crate) struct WebmJob<'a> {
    pub(crate) project: Arc<Project>,
    pub(crate) seq: ItemId,
    pub(crate) range: TimeRange,
    pub(crate) settings: &'a ExportSettings,
    pub(crate) sources: &'a dyn SourceProvider,
    pub(crate) progress: &'a Progress,
    pub(crate) cancelled: &'a dyn Fn() -> bool,
    pub(crate) batch: i64,
}

pub(crate) fn export_webm_vp8(job: WebmJob<'_>) -> Result<(u64, u64)> {
    let WebmJob { project, seq, range, settings, sources, progress, cancelled, batch } = job;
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

    let mut audio_out = if settings.include_audio {
        let mut audio_settings = settings.clone();
        audio_settings.audio.sample_rate = Some(OPUS_RATE);
        let mut out = AudioOut::new(project, seq, &audio_settings, range)?;
        if out.channels > 2 {
            return Err(ExportError::Unsupported("WebM Opus supports mono or stereo audio only".into()));
        }
        if out.remaining() > 0 {
            out.measure(&audio_settings, sources, cancelled)?;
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
    let mut vspec = TrackSpec::new(TrackKind::Video, "V_VP8");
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

    let vp8_params = Vp8Params { quality: settings.quality.clamp(0, 100), loop_filter: None };

    let mut pcm_buf: Vec<f32> = Vec::new();
    let mut audio_samples_written: u64 = 0;
    let ch = usize::from(opus_channels);

    let mut done = 0u64;
    let mut idx = f0;
    while idx < f1 {
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        let end = (idx + batch).min(f1);
        let frames: Vec<Vec<u8>> = (idx..end)
            .into_par_iter()
            .map(|fi| {
                let (rgba, _) = pipe.frame(fi, sources);
                let encoded = encode_rgba(&rgba, w, h, &vp8_params).map_err(|e| ExportError::Encode(format!("vp8 encode: {e}")))?;
                Ok(encoded.data)
            })
            .collect::<Result<Vec<_>>>()?;

        for (offset, data) in frames.into_iter().enumerate() {
            let f = idx + offset as i64;
            let pts_ns = ((f - f0) as u128 * u128::from(frame_ns)) as i64;
            if let (Some(a), Some(enc)) = (audio_out.as_mut(), opus.as_mut()) {
                let target_samples = (u128::from(pts_ns.max(0) as u64) * u128::from(OPUS_RATE) / 1_000_000_000) as u64;
                loop {
                    if cancelled() {
                        return Err(ExportError::Cancelled);
                    }
                    let frame_floats = OPUS_FRAME_SAMPLES * ch;
                    while pcm_buf.len() >= frame_floats {
                        let audio_pts_ns = (audio_samples_written * 1_000_000_000 / u64::from(OPUS_RATE)) as i64;
                        if audio_pts_ns > pts_ns {
                            break;
                        }
                        let pkt = enc.encode_float(&pcm_buf[..frame_floats]).map_err(|e| ExportError::Encode(format!("opus encode: {e}")))?;
                        writer.write_frame(1, audio_pts_ns, true, &pkt, None).map_err(|e| ExportError::Encode(format!("webm write audio: {e}")))?;
                        pcm_buf.drain(..frame_floats);
                        audio_samples_written += OPUS_FRAME_SAMPLES as u64;
                    }
                    let pulled_so_far = audio_samples_written + (pcm_buf.len() / ch) as u64;
                    let chunk = target_samples.saturating_sub(pulled_so_far).min(a.remaining()).min((OPUS_FRAME_SAMPLES * 4) as u64);
                    if chunk == 0 {
                        break;
                    }
                    let Some(planar) = a.pull(a.out.saturating_add(chunk as i64), sources) else {
                        break;
                    };
                    pcm_buf.extend_from_slice(&interleave(&planar));
                }
            }
            writer.write_frame(0, pts_ns, true, &data, None).map_err(|e| ExportError::Encode(format!("webm write video: {e}")))?;
        }

        done += (end - idx) as u64;
        if !settings.part_of_batch {
            progress.done.store(done, Ordering::Relaxed);
        }
        idx = end;
    }

    if let (Some(a), Some(enc)) = (audio_out.as_mut(), opus.as_mut()) {
        while a.remaining() > 0 {
            if cancelled() {
                return Err(ExportError::Cancelled);
            }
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
        let pre_skip_floats = usize::from(enc.pre_skip()) * ch;
        if pre_skip_floats > 0 {
            pcm_buf.resize(pcm_buf.len() + pre_skip_floats, 0.0);
        }
        let frame_floats = OPUS_FRAME_SAMPLES * ch;
        while pcm_buf.len() >= frame_floats {
            let pkt = enc.encode_float(&pcm_buf[..frame_floats]).map_err(|e| ExportError::Encode(format!("opus encode: {e}")))?;
            let pts_ns = (audio_samples_written * 1_000_000_000 / u64::from(OPUS_RATE)) as i64;
            writer.write_frame(1, pts_ns, true, &pkt, None).map_err(|e| ExportError::Encode(format!("webm write audio: {e}")))?;
            pcm_buf.drain(..frame_floats);
            audio_samples_written += OPUS_FRAME_SAMPLES as u64;
        }
        if !pcm_buf.is_empty() {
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
    fn vp8_webm_export_produces_valid_ebml_with_vp8_track() {
        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 0, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_vp8_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::Vp8,
            path: path.to_string_lossy().into_owned(),
            include_audio: false,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(3))),
            ..Default::default()
        };

        let progress = Progress::default();
        let report = export(&project, seq_id, &settings, &NoSources, &progress).expect("export vp8");
        assert!(report.bytes > 0);
        assert_eq!(report.frames, 3);

        let bytes = std::fs::read(&path).expect("read webm");
        assert!(bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]), "missing EBML header");

        let file = std::fs::File::open(&path).expect("open webm");
        let mkv = open(file).expect("demux webm");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "V_VP8"), "missing V_VP8 track");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn vp8_webm_export_with_audio_produces_vp8_and_opus_tracks() {
        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 1, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_vp8_audio_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::Vp8,
            path: path.to_string_lossy().into_owned(),
            include_audio: true,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(3))),
            ..Default::default()
        };

        let progress = Progress::default();
        let report = export(&project, seq_id, &settings, &NoSources, &progress).expect("export vp8 with audio");
        assert!(report.bytes > 0);
        assert_eq!(report.frames, 3);

        let file = std::fs::File::open(&path).expect("open webm");
        let mkv = open(file).expect("demux webm");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "V_VP8"), "missing V_VP8 track");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "A_OPUS"), "missing A_OPUS track");

        let _ = std::fs::remove_file(&path);
    }
}
