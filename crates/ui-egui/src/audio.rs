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
/// so at 2x its output samples represent twice the timeline duration.
///
/// For **forward** speeds the mixer is asked for `device_rate / speed`, a lower rate than normal,
/// so the device (which always runs at `device_rate`) plays the timeline back faster.
///
/// For **reverse** speeds the mixer rate equals `device_rate`: the device still runs at its
/// natural rate, and the reverse mixer walks the timeline backward at `abs(speed)`.
///
/// Speeds outside 0.5×–4× in either direction (for example ¼× slow shuttle and 8×) stay silent.
pub(crate) fn shuttle_mix_rate(device_rate: u32, speed: f64) -> Option<u32> {
    if device_rate == 0 || !speed.is_finite() {
        return None;
    }
    let abs = speed.abs();
    if !(0.5..=4.0).contains(&abs) {
        return None;
    }
    if speed < 0.0 {
        // Reverse: device runs at its natural rate; the mixer closure handles reversal.
        return Some(device_rate);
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

/// Maximum pending prewarm requests queued for the background thread. Bounding the channel keeps
/// slow cold opens from accumulating an unbounded backlog across rapid seeks or dense timelines.
#[cfg(not(target_arch = "wasm32"))]
const PREWARM_QUEUE_CAP: usize = 64;

#[cfg(not(target_arch = "wasm32"))]
struct WarmReq {
    project: std::sync::Arc<filmcraft_project::Project>,
    item: filmcraft_project::ItemId,
    stream: usize,
    start_sample: i64,
    sample_rate: u32,
    clip_end: filmcraft_time::Tick,
}

#[cfg(not(target_arch = "wasm32"))]
struct PrewarmState {
    cursor_ticks: std::sync::atomic::AtomicI64,
    stop: std::sync::atomic::AtomicBool,
}

/// Pre-opens upcoming audio clip sources on a dedicated thread sharing the session's `MediaPool`,
/// cancelling stale queued work when the playhead moves past a clip or when playback stops.
#[cfg(not(target_arch = "wasm32"))]
struct AudioPrewarmer {
    tx: std::sync::mpsc::SyncSender<WarmReq>,
    sent: std::collections::HashSet<(filmcraft_project::ItemId, usize, i64, u32)>,
    state: std::sync::Arc<PrewarmState>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AudioPrewarmer {
    fn drop(&mut self) {
        self.state.stop.store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn should_warm_req(req: &WarmReq, state: &PrewarmState) -> bool {
    use std::sync::atomic::Ordering;
    !state.stop.load(Ordering::Acquire) && req.clip_end.0 > state.cursor_ticks.load(Ordering::Acquire)
}

#[cfg(not(target_arch = "wasm32"))]
impl AudioPrewarmer {
    fn spawn(mut provider: filmcraft_engine::media_pool::PoolProvider) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<WarmReq>(PREWARM_QUEUE_CAP);
        let state = std::sync::Arc::new(PrewarmState { cursor_ticks: std::sync::atomic::AtomicI64::new(0), stop: std::sync::atomic::AtomicBool::new(false) });
        let worker_state = std::sync::Arc::clone(&state);
        std::thread::Builder::new()
            .name("filmcraft-audio-warm".into())
            .spawn(move || {
                use filmcraft_render::SourceProvider;
                use std::sync::atomic::Ordering;
                while let Ok(req) = rx.recv() {
                    if worker_state.stop.load(Ordering::Acquire) {
                        break;
                    }
                    if !should_warm_req(&req, &worker_state) {
                        continue;
                    }
                    if !std::sync::Arc::ptr_eq(&req.project, &provider.project) {
                        provider.project = req.project;
                    }
                    if let Some(src) = provider.source(req.item)
                        && src.info().has_audio()
                    {
                        let _ = src.audio_stream(req.stream, req.start_sample, 256, req.sample_rate);
                    }
                }
            })
            .ok()?;
        Some(Self { tx, sent: std::collections::HashSet::new(), state })
    }

    fn warm_upcoming(&mut self, project: &std::sync::Arc<filmcraft_project::Project>, seq: &filmcraft_project::Sequence, cursor_samples: i64, sr: u32) {
        if sr == 0 {
            return;
        }
        let now = filmcraft_time::Tick::from_units(cursor_samples.max(0), i64::from(sr));
        self.state.cursor_ticks.store(now.0, std::sync::atomic::Ordering::Release);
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
                let start_sample = it.source_in.to_units_floor(i64::from(sr)).max(0);
                let key = (it.item, it.audio_stream, start_sample, sr);
                if self.sent.contains(&key) {
                    continue;
                }
                let req = WarmReq {
                    project: std::sync::Arc::clone(project),
                    item: it.item,
                    stream: it.audio_stream,
                    start_sample,
                    sample_rate: sr,
                    clip_end: it.end(),
                };
                if self.tx.try_send(req).is_ok() {
                    self.sent.insert(key);
                }
            }
        }
    }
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
    #[cfg(not(target_arch = "wasm32"))]
    let mut prewarmer = if update_sources {
        let mut w = AudioPrewarmer::spawn(session.media.provider(project.clone(), session.services.clone()));
        if let (Some(w), Some(seq)) = (w.as_mut(), project.sequence(seq_id)) {
            let seq_sr = seq.settings.sample_rate;
            let ph = session.playhead().to_units_floor(i64::from(seq_sr));
            w.warm_upcoming(&project, seq, ph, seq_sr);
        }
        w
    } else {
        None
    };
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
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = prewarmer.as_mut() {
            let seq_cursor = if seq_sr == sr || sr == 0 { cursor } else { (cursor as i128 * i128::from(seq_sr) / i128::from(sr)) as i64 };
            w.warm_upcoming(&project, seq, seq_cursor, seq_sr);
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

    #[test]
    fn prewarmer_warms_reused_media_at_distinct_source_offsets_and_respects_horizon_and_mute() {
        use super::{AudioPrewarmer, PREWARM_LOOKAHEAD_S, PREWARM_QUEUE_CAP, PrewarmState, should_warm_req};
        use filmcraft_time::Tick;
        use std::sync::atomic::{AtomicBool, AtomicI64};

        let wav = write_wav16(&[0.1; 48_000 * CHANNELS], CHANNELS as u16, RATE);
        let files = Arc::new(AudioFiles { original: wav.clone(), proxy: wav, opens: AtomicUsize::new(0) });
        let mut session = Session::new(files);
        let item_a =
            filmcraft_engine::commands::import_bytes(&mut session, ORIGINAL, write_wav16(&[0.1; 96_000 * CHANNELS], CHANNELS as u16, RATE).into(), None)
                .unwrap();
        let item_b =
            filmcraft_engine::commands::import_bytes(&mut session, PROXY, write_wav16(&[0.2; 48_000 * CHANNELS], CHANNELS as u16, RATE).into(), None).unwrap();
        let seq_res = session.execute("file.newSequence", json!({"name": "PrewarmTest", "video": 1, "audio": 2, "sampleRate": RATE})).unwrap();
        let seq_id = ItemId(seq_res["sequence"].as_u64().unwrap());

        let one_s = Tick::from_seconds_f64(1.0).0;
        let far = Tick::from_seconds_f64(PREWARM_LOOKAHEAD_S + 2.0).0;
        // Same media item placed twice on A1 with different source_in offsets (0s and 1s).
        session.execute("timeline.place", json!({"item": item_a.0, "track": "A1", "time": 0, "duration": one_s, "sourceIn": 0})).unwrap();
        session.execute("timeline.place", json!({"item": item_a.0, "track": "A1", "time": one_s, "duration": one_s, "sourceIn": one_s})).unwrap();
        // Far clip beyond lookahead horizon (must not be enqueued at t=0).
        session.execute("timeline.place", json!({"item": item_b.0, "track": "A1", "time": far, "duration": one_s})).unwrap();
        // Muted track clip within horizon (must not be enqueued).
        session.execute("timeline.place", json!({"item": item_b.0, "track": "A2", "time": 0, "duration": one_s})).unwrap();
        let a2_id = session.active_sequence().unwrap().audio_tracks[1].id;
        session.execute("timeline.setTrack", json!({"track": a2_id.0, "muted": true})).unwrap();

        let (tx, rx) = std::sync::mpsc::sync_channel(PREWARM_QUEUE_CAP);
        let state = Arc::new(PrewarmState { cursor_ticks: AtomicI64::new(0), stop: AtomicBool::new(false) });
        let mut prewarmer = AudioPrewarmer { tx, sent: std::collections::HashSet::new(), state: Arc::clone(&state) };
        let seq = session.project.sequence(seq_id).unwrap();
        prewarmer.warm_upcoming(&session.project, seq, 0, RATE);
        // Second call at the same cursor must not enqueue duplicates.
        prewarmer.warm_upcoming(&session.project, seq, 0, RATE);

        let mut reqs = Vec::new();
        while let Ok(r) = rx.try_recv() {
            reqs.push(r);
        }
        assert_eq!(reqs.len(), 2, "same media at two source_in offsets must queue two distinct warm requests; muted and far clips must be skipped");
        reqs.sort_by_key(|r| r.clip_end);
        assert_eq!(reqs[0].item, item_a);
        assert_eq!(reqs[1].item, item_a);
        assert_ne!(reqs[0].start_sample, reqs[1].start_sample, "distinct source_in offsets must produce distinct start_sample values");
        assert!(reqs[0].clip_end < reqs[1].clip_end);

        // Advancing playhead to clip 0's end marks clip 0 stale while keeping clip 1 eligible.
        state.cursor_ticks.store(reqs[0].clip_end.0, Ordering::Release);
        assert!(!should_warm_req(&reqs[0], &state), "passed clip must be skipped");
        assert!(should_warm_req(&reqs[1], &state), "upcoming clip must still be warmed");

        // Dropping the prewarmer cancels remaining queued work.
        drop(prewarmer);
        assert!(!should_warm_req(&reqs[1], &state), "dropping prewarmer must cancel queued work");
    }
}
