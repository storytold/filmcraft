use super::{Session, panels};

/// How long (s) the audio clock may stand still during playback before the wall clock takes over.
/// An output stream can open and then never call back (ALSA with a busy or misconfigured device,
/// #136); playback must not freeze on it. Devices that are slow to start (Bluetooth) stay well
/// under this.
pub const AUDIO_STALL_S: f64 = 1.0;

/// How often (s) playback re-opens the output after its stream or device failed, while playing
/// goes on silently on the wall clock. Reopening is what pause/play does by hand; doing it on a
/// timer brings the sound back when the device recovers (#2503).
pub const AUDIO_RETRY_S: f64 = 2.0;

/// Effective sample rate for shuttle playback. The audio device still runs at `device_rate`,
/// so at 2x its output samples represent twice the timeline duration. Reverse and
/// extreme shuttle speeds remain silent rather than asking the mixer for invalid rates.
pub(crate) fn shuttle_mix_rate(device_rate: u32, speed: f64) -> Option<u32> {
    if device_rate == 0 || !speed.is_finite() || !(0.5..=4.0).contains(&speed) {
        return None;
    }
    let rate = (f64::from(device_rate) / speed).round();
    if !(1.0..=f64::from(u32::MAX)).contains(&rate) {
        return None;
    }
    Some(rate as u32)
}

/// How far ahead of the audio playhead (seconds) to pre-open upcoming clip sources on a background
/// thread so cold MP3/MOV/WAV opens never drain the mix-ahead ring buffer at a cut.
#[cfg(not(target_arch = "wasm32"))]
const PREWARM_LOOKAHEAD_S: f64 = 4.0;

#[cfg(not(target_arch = "wasm32"))]
struct WarmReq {
    item: filmcraft_project::ItemId,
    stream: usize,
    start_sample: i64,
    sample_rate: u32,
}

/// Pre-opens upcoming audio clip sources on a dedicated thread sharing the session's `MediaPool`,
/// stopping automatically when dropped at the end of playback.
#[cfg(not(target_arch = "wasm32"))]
struct AudioPrewarmer {
    tx: std::sync::mpsc::Sender<WarmReq>,
    sent: std::collections::HashSet<(filmcraft_project::ItemId, usize)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl AudioPrewarmer {
    fn spawn(provider: filmcraft_engine::media_pool::PoolProvider) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<WarmReq>();
        std::thread::Builder::new()
            .name("filmcraft-audio-warm".into())
            .spawn(move || {
                use filmcraft_render::SourceProvider;
                while let Ok(req) = rx.recv() {
                    if let Some(src) = provider.source(req.item)
                        && src.info().has_audio()
                    {
                        let _ = src.audio_stream(req.stream, req.start_sample, 256, req.sample_rate);
                    }
                }
            })
            .ok()?;
        Some(Self { tx, sent: std::collections::HashSet::new() })
    }

    fn warm_upcoming(&mut self, seq: &filmcraft_project::Sequence, cursor_samples: i64, sr: u32) {
        if sr == 0 {
            return;
        }
        let now = filmcraft_time::Tick::from_units(cursor_samples.max(0), sr as i64);
        let horizon = now + filmcraft_time::Tick::from_seconds_f64(PREWARM_LOOKAHEAD_S);
        let any_solo = seq.audio_tracks.iter().any(|t| t.solo);
        for tr in &seq.audio_tracks {
            if tr.muted || (any_solo && !tr.solo) {
                continue;
            }
            for it in &tr.items {
                if !it.enabled || it.end() <= now || it.start > horizon {
                    continue;
                }
                let key = (it.item, it.audio_stream);
                if self.sent.insert(key) {
                    let start_sample = it.source_in.to_units_floor(sr as i64).max(0);
                    let _ = self.tx.send(WarmReq { item: it.item, stream: it.audio_stream, start_sample, sample_rate: sr });
                }
            }
        }
    }
}

/// The program mix that playback plays: `mix(device_frame, interleaved, channels)` renders the
/// active sequence at device rate `sr` from `device_frame`, with the live project snapshot (edits
/// made while playing are heard), Output Mapping, the 5.1 mixdown and voice-over cues.
pub fn playback_mix(session: &Session, seq_id: filmcraft_project::ItemId, sr: u32) -> impl FnMut(i64, &mut [f32], usize) + Send + 'static {
    let project = session.project.clone();
    let provider = session.media.provider(project.clone(), session.services.clone());
    #[cfg(not(target_arch = "wasm32"))]
    let mut prewarmer = AudioPrewarmer::spawn(session.media.provider(project.clone(), session.services.clone()));
    #[cfg(not(target_arch = "wasm32"))]
    if let (Some(w), Some(seq)) = (prewarmer.as_mut(), project.sequence(seq_id)) {
        let seq_sr = seq.settings.sample_rate;
        let ph = session.playhead().to_units_floor(seq_sr as i64);
        w.warm_upcoming(seq, ph, seq_sr);
    }
    let previews = session.previews.clone();
    // Settings ▸ Audio Hardware ▸ Output Mapping
    let map = [session.prefs.audio_hardware.map_left, session.prefs.audio_hardware.map_right];
    // Preferences ▸ Audio ▸ 5.1 Mixdown Type: how a 5.1 Mix plays on a stereo device
    let mixdown = filmcraft_audio_dsp::channels::Mixdown::from_id(&session.prefs.audio.mixdown_type).unwrap_or_default();
    let cues = panels::voiceover::cues(session, sr);
    previews.live.publish_project(project.clone());
    let mut resampler = None;
    move |cursor: i64, buf: &mut [f32], ch: usize| {
        // the newest project snapshot: mixer moves and other edits are heard while playing
        let project = previews.live.project().filter(|p| p.sequence(seq_id).is_some()).unwrap_or_else(|| project.clone());
        let Some(seq) = project.sequence(seq_id) else {
            buf.fill(0.0);
            return;
        };
        let n = buf.len() / ch.max(1);
        let seq_sr = seq.settings.sample_rate;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = prewarmer.as_mut() {
            let seq_cursor = if seq_sr == sr || sr == 0 { cursor } else { (cursor as f64 * seq_sr as f64 / sr as f64).floor() as i64 };
            w.warm_upcoming(seq, seq_cursor, seq_sr);
        }
        // a 5.1 Mix plays as six channels (L, R, C, LFE, Ls, Rs) on a device with at least six
        use filmcraft_audio_dsp::channels::Layout;
        let layout = if ch >= 6 && seq.settings.audio_master == filmcraft_project::AudioChannels::Surround51 { Layout::Surround51 } else { Layout::Stereo };
        let mix = if seq_sr == sr {
            previews.mix_layout(&project, seq_id, cursor, n, &provider, filmcraft_engine::previews::MixOutput { layout, mixdown })
        } else {
            // Mix at the sequence rate as one continuous stream, interpolated to the device rate
            // (started afresh when the rate or the channel layout changes while playing).
            let key = (seq_sr, layout);
            if resampler.as_ref().is_none_or(|(k, _)| *k != key) {
                resampler = Some((key, filmcraft_audio_dsp::resample::StreamResampler::new(seq_sr, sr)));
            }
            let Some((_, r)) = resampler.as_mut() else {
                buf.fill(0.0);
                return;
            };
            let channels = r.process(cursor, n, |s0, m| {
                previews.mix_layout(&project, seq_id, s0, m, &provider, filmcraft_engine::previews::MixOutput { layout, mixdown }).channels
            });
            filmcraft_frame::AudioBuffer { sample_rate: sr, channels }
        };
        if layout == Layout::Surround51 {
            buf.fill(0.0);
            for (i, frame) in buf.chunks_mut(ch).enumerate() {
                for (c, x) in frame.iter_mut().take(6).enumerate() {
                    *x = mix.channels[c][i];
                }
            }
        } else {
            filmcraft_engine::settings::map_output(&mix.channels[0], &mix.channels[1.min(mix.channels.len() - 1)], buf, ch, map);
        }
        panels::voiceover::mix_cues(buf, ch, cursor, &cues);
    }
}
