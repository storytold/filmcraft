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

/// Per outage. A reopened stream can still have a permanently frozen clock.
pub(crate) const MAX_AUDIO_RETRIES: u8 = 3;

impl super::Playback {
    /// Consume a due retry once. Opening the device can block the UI thread.
    pub(crate) fn begin_audio_retry(&mut self, now: f64) -> bool {
        if self.audio_clock || self.audio_retry_at <= 0.0 || now < self.audio_retry_at {
            return false;
        }
        self.audio_retry_at = 0.0;
        self.audio_retry_attempts = self.audio_retry_attempts.saturating_add(1);
        true
    }

    /// A loop can end before a replacement stream plays its first sample. Keep that attempt
    /// in the same outage so short loops cannot repeatedly open a frozen device.
    pub(crate) fn interrupt_retry_for_loop(&mut self, now: f64, status: &mut String) -> bool {
        if !self.audio_clock || self.audio_retry_attempts == 0 {
            return false;
        }
        self.audio_clock = false;
        self.schedule_audio_retry(now.max(self.audio_seen.1), status);
        true
    }

    /// Preserve the delay and attempt limit when the transport loops.
    pub(crate) fn waiting_for_audio(&self) -> bool {
        !self.audio_clock && (self.audio_retry_at > 0.0 || self.audio_retry_attempts >= MAX_AUDIO_RETRIES)
    }

    /// Schedule from the end of a failed attempt, including a stream that opened but never played.
    pub(crate) fn schedule_audio_retry(&mut self, now: f64, status: &mut String) {
        if self.audio_retry_attempts < MAX_AUDIO_RETRIES {
            self.audio_retry_at = now + AUDIO_RETRY_S;
        } else {
            self.audio_retry_at = 0.0;
            *status = tl!("Audio retries stopped. Playback will continue without sound. Pause and play to try again.").into();
        }
    }

    /// Report recovery once the replacement stream actually consumes samples.
    pub(crate) fn audio_progress(&mut self, frames: u64, now: f64, status: &mut String) {
        self.audio_seen = (frames, now.max(self.audio_seen.1));
        if self.audio_retry_attempts > 0 {
            self.audio_retry_attempts = 0;
            *status = tl!("Audio output recovered.").into();
        }
    }
}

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

/// The program mix that playback plays: `mix(device_frame, interleaved, channels)` renders the
/// active sequence at device rate `sr` from `device_frame`, with the live project snapshot (edits
/// made while playing are heard), Output Mapping, the 5.1 mixdown and voice-over cues.
pub fn playback_mix(session: &Session, seq_id: filmcraft_project::ItemId, sr: u32) -> impl FnMut(i64, &mut [f32], usize) + Send + 'static {
    // Desktop Program playback resolves and decodes on its mix-ahead worker. Web mixes in
    // the output callback, where switching to a cold source could open a file.
    playback_mix_with_sources(session, seq_id, sr, !cfg!(target_arch = "wasm32"))
}

/// Scrubbing mixes directly in the output callback and keeps its startup sources.
pub(super) fn scrub_mix(session: &Session, seq_id: filmcraft_project::ItemId, sr: u32) -> impl FnMut(i64, &mut [f32], usize) + Send + 'static {
    playback_mix_with_sources(session, seq_id, sr, false)
}

fn playback_mix_with_sources(
    session: &Session,
    seq_id: filmcraft_project::ItemId,
    sr: u32,
    update_sources: bool,
) -> impl FnMut(i64, &mut [f32], usize) + Send + 'static {
    let project = session.project.clone();
    let mut provider = session.media.provider(project.clone(), session.services.clone());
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
        // New pulls use the same snapshot as the sequence, with any samples
        // retained for interpolation still owned by the resampler.
        if update_sources && !std::sync::Arc::ptr_eq(&project, &provider.project) {
            provider.project = project.clone();
        }
        let n = buf.len() / ch.max(1);
        let seq_sr = seq.settings.sample_rate;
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use filmcraft_engine::Services;
    use filmcraft_media::wav::write_wav16;
    use filmcraft_project::ItemId;
    use serde_json::json;

    use super::{Session, playback_mix};

    const RATE: u32 = 48_000;
    const DEVICE_RATE: u32 = 44_100;
    const CHANNELS: usize = 2;
    const FRAMES: usize = 512;
    const ORIGINAL: &str = "original.wav";
    const PROXY: &str = "proxy.wav";

    struct AudioFiles {
        original: Vec<u8>,
        proxy: Vec<u8>,
        opens: AtomicUsize,
    }

    impl Services for AudioFiles {
        fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            match path {
                ORIGINAL => Ok(self.original.clone()),
                PROXY => Ok(self.proxy.clone()),
                _ => Err(io::ErrorKind::NotFound.into()),
            }
        }

        fn write_file(&self, _: &str, _: &[u8]) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    fn proxied_playback() -> (Session, Arc<AudioFiles>, ItemId, ItemId) {
        // Synthetic stereo WAVs with matching stream layouts and opposite nonzero PCM.
        let files = Arc::new(AudioFiles {
            original: write_wav16(&[0.25; 4800 * CHANNELS], CHANNELS as u16, RATE),
            proxy: write_wav16(&[-0.25; 4800 * CHANNELS], CHANNELS as u16, RATE),
            opens: AtomicUsize::new(0),
        });
        let mut session = Session::new(files.clone());
        let item = filmcraft_engine::commands::import_bytes(&mut session, ORIGINAL, files.original.clone().into(), None).unwrap();
        session.execute("file.newSequence", json!({"fromItem": item.0, "video": 1, "audio": 1})).unwrap();
        let seq_id = session.state.active_sequence.unwrap();
        assert_eq!(session.active_sequence().unwrap().settings.sample_rate, RATE);
        session.execute("media.attachProxies", json!({"item": item.0, "path": PROXY})).unwrap();
        session.media.set_use_proxies(true);

        session.media.full_res_source(&session.project, item, &*files).unwrap();
        session.media.source_for(&session.project, item, &*files).unwrap();
        (session, files, item, seq_id)
    }

    fn mix_buffer(mix: &mut impl FnMut(i64, &mut [f32], usize), cursor: i64, files: &AudioFiles) -> [f32; FRAMES * CHANNELS] {
        let opens = files.opens.load(Ordering::Relaxed);
        let mut buffer = [0.0; FRAMES * CHANNELS];
        mix(cursor, &mut buffer, CHANNELS);
        assert_eq!(files.opens.load(Ordering::Relaxed), opens, "mixing prewarmed media must not open either file");
        buffer
    }

    fn detach_proxy(session: &mut Session, item: ItemId) {
        let prior = session.project.clone();
        assert_eq!(session.execute("media.detachProxies", json!({"items": [item.0]})).unwrap()["detached"], 1);
        assert!(!Arc::ptr_eq(&prior, &session.project));
        assert!(Arc::ptr_eq(&session.previews.live.project().unwrap(), &session.project));
        assert!(session.media.use_proxies());
    }

    #[test]
    fn same_rate_playback_mixes_original_in_next_block_after_detaching_proxy() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut mix = playback_mix(&session, seq_id, RATE);
        assert!(mix_buffer(&mut mix, 0, &files).iter().all(|&sample| sample < -0.05), "first block must come from the proxy");

        detach_proxy(&mut session, item);
        assert!(mix_buffer(&mut mix, FRAMES as i64, &files).iter().all(|&sample| sample > 0.05), "the next block must come from the original");
    }

    #[test]
    fn same_rate_playback_keeps_proxy_across_unchanged_snapshot() {
        let (session, files, _, seq_id) = proxied_playback();
        let mut mix = playback_mix(&session, seq_id, RATE);
        let first = mix_buffer(&mut mix, 0, &files);
        assert!(first.iter().all(|&sample| sample < -0.05), "first block must come from the proxy");
        assert!(Arc::ptr_eq(&session.previews.live.project().unwrap(), &session.project));
        let second = mix_buffer(&mut mix, FRAMES as i64, &files);
        assert_eq!(first, second);
    }

    #[test]
    fn sequence_scrub_in_both_monitors_keeps_startup_sources() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut program = super::scrub_mix(&session, seq_id, RATE);
        let mut source = crate::source_playback::scrub_mix(&session, seq_id, RATE, |err| panic!("{err}")).unwrap().unwrap();
        let first = mix_buffer(&mut program, 0, &files);
        assert!(first.iter().all(|&sample| sample < -0.05), "the startup source must be the proxy");
        assert_eq!(mix_buffer(&mut source, 0, &files), first);

        detach_proxy(&mut session, item);
        assert_eq!(mix_buffer(&mut program, FRAMES as i64, &files), first);
        assert_eq!(mix_buffer(&mut source, FRAMES as i64, &files), first);
    }

    #[test]
    fn unequal_rate_playback_switches_new_pulls_after_detaching_proxy() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut mix = playback_mix(&session, seq_id, DEVICE_RATE);
        let before = mix_buffer(&mut mix, 0, &files);
        assert!(before[CHANNELS..].iter().all(|&sample| sample < -0.05), "first block must come from the proxy");

        detach_proxy(&mut session, item);
        let after = mix_buffer(&mut mix, FRAMES as i64, &files);
        assert!(after[CHANNELS..].iter().all(|&sample| sample > 0.05), "new source pulls must use the original");
        for channel in 0..CHANNELS {
            // Output frame 512 is at source position 557 + 41/147. It
            // interpolates from retained proxy frame 556 to new original frame 557.
            let proxy = before[CHANNELS + channel];
            let original = after[CHANNELS + channel];
            let expected = proxy + (original - proxy) * (41.0 / 147.0);
            assert!((after[channel] - expected).abs() < 1e-5, "the boundary frame must retain its interpolation and phase");
        }
    }

    #[test]
    fn unequal_rate_playback_keeps_proxy_across_unchanged_snapshot() {
        let (session, files, _, seq_id) = proxied_playback();
        let mut mix = playback_mix(&session, seq_id, DEVICE_RATE);
        let first = mix_buffer(&mut mix, 0, &files);
        assert!(first[CHANNELS..].iter().all(|&sample| sample < -0.05), "first block must come from the proxy");
        assert!(Arc::ptr_eq(&session.previews.live.project().unwrap(), &session.project));
        let second = mix_buffer(&mut mix, FRAMES as i64, &files);
        let proxy_frame = &first[CHANNELS..2 * CHANNELS];
        let (frames, _) = second.as_chunks::<CHANNELS>();
        assert!(frames.iter().all(|frame| frame.as_slice() == proxy_frame), "an unchanged snapshot must keep the prewarmed proxy");
    }
}
