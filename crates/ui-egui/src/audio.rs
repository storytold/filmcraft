use super::{Session, panels};
use crate::live_sources::LiveSources;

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

/// The program mix that playback and scrubbing play: `mix(device_frame, interleaved, channels)`
/// renders the active sequence at device rate `sr` from `device_frame`, with the live project
/// snapshot (edits made while playing are heard, and media is read from where it names it now),
/// Output Mapping, the 5.1 mixdown and voice-over cues.
pub fn playback_mix(session: &Session, seq_id: filmcraft_project::ItemId, sr: u32) -> impl FnMut(i64, &mut [f32], usize) + Send + 'static {
    let mut sources = LiveSources::new(session);
    let previews = session.previews.clone();
    // Settings ▸ Audio Hardware ▸ Output Mapping
    let map = [session.prefs.audio_hardware.map_left, session.prefs.audio_hardware.map_right];
    // Preferences ▸ Audio ▸ 5.1 Mixdown Type: how a 5.1 Mix plays on a stereo device
    let mixdown = filmcraft_audio_dsp::channels::Mixdown::from_id(&session.prefs.audio.mixdown_type).unwrap_or_default();
    let cues = panels::voiceover::cues(session, sr);
    let mut resampler = None;
    move |cursor: i64, buf: &mut [f32], ch: usize| {
        // the newest project snapshot: mixer moves and other edits are heard while playing
        let project = sources.newest(|p| p.sequence(seq_id).is_some());
        let Some(seq) = project.sequence(seq_id) else {
            buf.fill(0.0);
            return;
        };
        let n = buf.len() / ch.max(1);
        let seq_sr = seq.settings.sample_rate;
        // a 5.1 Mix plays as six channels (L, R, C, LFE, Ls, Rs) on a device with at least six
        use filmcraft_audio_dsp::channels::Layout;
        let layout = if ch >= 6 && seq.settings.audio_master == filmcraft_project::AudioChannels::Surround51 { Layout::Surround51 } else { Layout::Stereo };
        let mut mix = |start: i64, frames: usize| {
            sources.mix(&project, |sources| {
                previews.mix_layout(&project, seq_id, start, frames, sources, filmcraft_engine::previews::MixOutput { layout, mixdown })
            })
        };
        let mix = if seq_sr == sr {
            mix(cursor, n)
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
            // samples kept for interpolation stay the resampler's when a source changes
            let channels = r.process(cursor, n, |start, frames| mix(start, frames).channels);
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
    use std::collections::BTreeMap;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, SystemTime};

    use filmcraft_engine::Services;
    use filmcraft_frame::{AudioBuffer, VideoFrame};
    use filmcraft_media::generators::{Generator, GeneratorSource};
    use filmcraft_media::wav::write_wav16;
    use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, SharedSource};
    use filmcraft_project::{FileStamp, ItemId, MediaRef};
    use serde_json::json;

    use super::{Session, playback_mix};
    use crate::scrub::tests::{Fill, Out};

    const RATE: u32 = 48_000;
    const DEVICE_RATE: u32 = 44_100;
    const CHANNELS: usize = 2;
    const FRAMES: usize = 512;
    const ORIGINAL: &str = "original.wav";
    const PROXY: &str = "proxy.wav";
    const LINKED: &str = "linked.wav";
    const OTHER_PROJECT: &str = "other.fcproj";
    /// Longer than any file here takes to open, also on a machine that is busy with other work.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// Files whose sound is one constant level each.
    #[derive(Default)]
    struct AudioFiles {
        /// Each file's bytes, and how often it was written.
        files: Mutex<BTreeMap<String, (Vec<u8>, u32)>>,
        opens: AtomicUsize,
        /// While set, a read waits, as one of a slow disk does.
        held: Mutex<bool>,
        released: Condvar,
        /// How many reads find the bytes still being fetched, as a browser's first ones of a file do.
        deferred: AtomicUsize,
    }

    impl AudioFiles {
        fn write(&self, path: &str, level: f32) {
            let mut files = self.files.lock().unwrap();
            let file = files.entry(path.to_owned()).or_default();
            *file = (write_wav16(&[level; 9600 * CHANNELS], CHANNELS as u16, RATE), file.1 + 1);
        }

        fn hold(&self, held: bool) {
            *self.held.lock().unwrap() = held;
            self.released.notify_all();
        }
    }

    /// Whether this read is one of the `deferred` ones left.
    fn fetching(deferred: &AtomicUsize) -> bool {
        deferred.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).is_ok()
    }

    impl Services for AudioFiles {
        fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            if self.released.wait_timeout_while(self.held.lock().unwrap(), PATIENCE, |held| *held).unwrap().1.timed_out() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if fetching(&self.deferred) {
                return Err(filmcraft_media::pending::would_block());
            }
            self.files.lock().unwrap().get(path).map(|(bytes, _)| bytes.clone()).ok_or_else(|| io::ErrorKind::NotFound.into())
        }

        fn write_file(&self, _: &str, _: &[u8]) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }

        fn file_stamp(&self, path: &str) -> io::Result<Option<FileStamp>> {
            let files = self.files.lock().unwrap();
            let (bytes, written) = files.get(path).ok_or(io::ErrorKind::NotFound)?;
            Ok(Some(FileStamp::new(bytes.len() as u64, SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(*written)))))
        }
    }

    /// A project with a clip of the original in a sequence.
    fn project(files: &Arc<AudioFiles>) -> (Session, ItemId, ItemId) {
        let mut session = Session::new(files.clone());
        let original = files.read_file(ORIGINAL).unwrap();
        let item = filmcraft_engine::commands::import_bytes(&mut session, ORIGINAL, original.into(), None).unwrap();
        session.execute("file.newSequence", json!({"fromItem": item.0, "video": 1, "audio": 1})).unwrap();
        let seq_id = session.state.active_sequence.unwrap();
        assert_eq!(session.active_sequence().unwrap().settings.sample_rate, RATE);
        (session, item, seq_id)
    }

    /// Open another project, whose clip and sequence have the ids of [`project`]'s: the clip is a file at `level`.
    fn open_other_project(session: &mut Session, files: &Arc<AudioFiles>, level: f32) {
        let media = std::path::absolute("other.wav").unwrap().into_os_string().into_string().unwrap();
        files.write(&media, level);
        let (mut other, item, _) = project(files);
        Arc::make_mut(&mut other.project).item_mut(item).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: media };
        files.files.lock().unwrap().insert(OTHER_PROJECT.into(), (filmcraft_format::encode(&other.project, false), 1));
        session.execute("file.open", json!({"path": OTHER_PROJECT, "force": true})).unwrap();
    }

    fn proxied_playback() -> (Session, Arc<AudioFiles>, ItemId, ItemId) {
        let files = Arc::new(AudioFiles::default());
        files.write(ORIGINAL, 0.25);
        files.write(PROXY, -0.25);
        let (mut session, item, seq_id) = project(&files);
        session.execute("media.attachProxies", json!({"item": item.0, "path": PROXY})).unwrap();
        session.media.set_use_proxies(true);

        session.media.full_res_source(&session.project, item, &*files).unwrap();
        session.media.source_for(&session.project, item, &*files).unwrap();
        (session, files, item, seq_id)
    }

    type Mix = Box<dyn FnMut(i64, &mut [f32], usize) + Send>;

    /// The mixes that play `item`'s sound: the sequence's, played or scrubbed in the Program monitor, and what the
    /// Source monitor scrubs of the sequence and of the clip.
    fn mixes(session: &Session, seq_id: ItemId, item: ItemId) -> [(&'static str, Mix); 3] {
        [0, 1, 2].map(|which| start(session, seq_id, item, which))
    }

    /// Start one of [`mixes`] alone.
    fn start(session: &Session, seq_id: ItemId, item: ItemId, which: usize) -> (&'static str, Mix) {
        let source = |id| crate::source_playback::scrub_mix(session, id, RATE, |err| panic!("{err}")).unwrap().unwrap();
        match which {
            0 => ("Program", Box::new(playback_mix(session, seq_id, RATE))),
            1 => ("Source sequence", source(seq_id)),
            _ => ("Source clip", source(item)),
        }
    }

    fn mix_any(mix: &mut impl FnMut(i64, &mut [f32], usize), cursor: i64) -> [f32; FRAMES * CHANNELS] {
        let mut buffer = [0.0; FRAMES * CHANNELS];
        mix(cursor, &mut buffer, CHANNELS);
        buffer
    }

    fn mix_buffer(mix: &mut impl FnMut(i64, &mut [f32], usize), cursor: i64, files: &AudioFiles) -> [f32; FRAMES * CHANNELS] {
        let opens = files.opens.load(Ordering::Relaxed);
        let buffer = mix_any(mix, cursor);
        assert_eq!(files.opens.load(Ordering::Relaxed), opens, "mixing prewarmed media must not open either file");
        buffer
    }

    fn is_proxy(buffer: &[f32]) -> bool {
        buffer.iter().all(|&sample| sample < -0.05)
    }

    fn is_original(buffer: &[f32]) -> bool {
        buffer.iter().all(|&sample| sample > 0.05)
    }

    /// What the mixes of the open project read next.
    fn published(session: &Session) -> Arc<filmcraft_project::Project> {
        session.previews.live.project(session.document_epoch).unwrap()
    }

    fn detach_proxy(session: &mut Session, item: ItemId) {
        let prior = session.project.clone();
        assert_eq!(session.execute("media.detachProxies", json!({"items": [item.0]})).unwrap()["detached"], 1);
        assert!(!Arc::ptr_eq(&prior, &session.project));
        assert!(Arc::ptr_eq(&published(session), &session.project));
        assert!(session.media.use_proxies());
    }

    #[test]
    fn the_next_block_is_the_original_after_detaching_the_proxy() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut mixes = mixes(&session, seq_id, item);
        for (name, mix) in &mut mixes {
            assert!(is_proxy(&mix_buffer(mix, 0, &files)), "{name}: the first block must come from the proxy");
        }

        detach_proxy(&mut session, item);
        for (name, mix) in &mut mixes {
            assert!(is_original(&mix_buffer(mix, FRAMES as i64, &files)), "{name}: the next block must come from the original");
        }
    }

    /// The watcher refreshes a file between commands, from the interface's own tick.
    #[test]
    fn the_next_block_is_the_original_after_a_refresh_makes_the_proxy_stale() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let look = |session: &mut Session| {
            session.start_media_scan();
            let started = std::time::Instant::now();
            loop {
                if let Some(refreshed) = session.poll_media_scan() {
                    return refreshed.unwrap()["refreshed"].clone();
                }
                assert!(started.elapsed() < PATIENCE, "the look never finished");
                std::thread::yield_now();
            }
        };
        look(&mut session);
        let mut mixes = mixes(&session, seq_id, item);
        for (name, mix) in &mut mixes {
            assert!(is_proxy(&mix_buffer(mix, 0, &files)), "{name}: the first block must come from the proxy");
        }

        files.write(ORIGINAL, 0.5);
        assert_eq!(look(&mut session), json!([item.0]));
        for (name, mix) in &mut mixes {
            let next = mix_buffer(mix, FRAMES as i64, &files);
            assert!(is_original(&next), "{name}: the next block must come from the original");
        }
    }

    #[test]
    fn the_next_block_is_the_linked_file() {
        let (mut session, files, item, seq_id) = proxied_playback();
        detach_proxy(&mut session, item);
        files.write(LINKED, -0.5);
        let mut mixes = mixes(&session, seq_id, item);
        for (name, mix) in &mut mixes {
            assert!(is_original(&mix_buffer(mix, 0, &files)), "{name}: the first block must come from the original");
        }

        session.execute("media.relink", json!({"item": item.0, "path": LINKED, "force": true})).unwrap();
        for (name, mix) in &mut mixes {
            let next = mix_buffer(mix, FRAMES as i64, &files);
            assert!(next.iter().all(|&sample| sample < -0.05), "{name}: the next block must come from the linked file");
        }
    }

    /// The device callback, and the interface in a browser, mix the sound: they go on with the proxy, without waiting,
    /// until the original is open, however often its bytes have to be asked for.
    #[test]
    fn the_proxy_plays_on_while_the_original_opens() {
        for which in 0..3 {
            let (mut session, files, item, seq_id) = proxied_playback();
            // only the proxy is open, as in a project opened with it attached
            session.media.clear();
            session.media.source_for(&session.project, item, &*files).unwrap();
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            files.hold(true);
            files.deferred.store(2, Ordering::Relaxed);
            detach_proxy(&mut session, item);
            for block in 1..4 {
                assert!(is_proxy(&mix_any(&mut mix, block * FRAMES as i64)), "{name}: the proxy must play on while the original opens");
            }
            files.hold(false);
            proxy_until_original(name, &mut mix, 4 * FRAMES as i64);
        }
    }

    /// Mix the block at `cursor` again until it is the original's: until then it is the proxy's, never silent.
    fn proxy_until_original(name: &str, mix: &mut Mix, cursor: i64) {
        let started = std::time::Instant::now();
        loop {
            let next = mix_any(mix, cursor);
            if is_original(&next) {
                return;
            }
            assert!(is_proxy(&next), "{name}: no block may be silent");
            assert!(started.elapsed() < PATIENCE, "{name}: the original must play in the end");
            std::thread::yield_now();
        }
    }

    /// It stands in only until the picture finds the proxy, both where it took over and where the clip started on it.
    #[test]
    fn the_original_plays_for_a_proxy_that_is_missing() {
        for which in 0..3 {
            let (mut session, files, item, seq_id) = proxied_playback();
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            session.execute("media.attachProxies", json!({"item": item.0, "path": "missing.wav", "force": true})).unwrap();
            proxy_until_original(name, &mut mix, FRAMES as i64);
            assert!(is_original(&mix_buffer(&mut mix, 2 * FRAMES as i64, &files)), "{name}: the original must play on");
            let (_, mut started) = start(&session, seq_id, item, which);
            assert!(is_original(&mix_any(&mut started, 2 * FRAMES as i64)), "{name}: the original must play from the start");

            files.write("missing.wav", -0.25);
            session.media.source_for(&session.project, item, &*files).unwrap();
            for mix in [&mut mix, &mut started] {
                assert!(is_proxy(&mix_buffer(mix, 3 * FRAMES as i64, &files)), "{name}: the proxy must play once it is open");
            }
        }
    }

    /// The device callback opens no file for a clip that starts: it has the source the start found, also where that is
    /// the original for a proxy that is missing.
    #[test]
    fn a_clip_starts_with_the_source_it_was_found_to_have() {
        let (mut session, files, item, seq_id) = proxied_playback();
        session.execute("media.attachProxies", json!({"item": item.0, "path": "missing.wav", "force": true})).unwrap();
        let (_, mut mix) = start(&session, seq_id, item, 2);
        assert!(is_original(&mix_buffer(&mut mix, 0, &files)));
    }

    /// The device callback must not unwind, nor every block try a file that no decoder survives. A change to one that
    /// opens is still heard.
    #[test]
    fn the_proxy_plays_on_when_opening_the_original_panics() {
        for which in 0..3 {
            let (mut session, files, item, seq_id) = proxied_playback();
            session.media.clear();
            session.media.source_for(&session.project, item, &*files).unwrap();
            session.media.register_opener(|name, _| (name == ORIGINAL).then(|| panic!("a damaged file")));
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            let opens = files.opens.load(Ordering::Relaxed);
            detach_proxy(&mut session, item);
            let started = std::time::Instant::now();
            let mut after = 0;
            while after < 20 {
                assert!(is_proxy(&mix_any(&mut mix, FRAMES as i64)), "{name}: the proxy must play on");
                assert!(started.elapsed() < PATIENCE, "{name}: the original must be tried");
                after += usize::from(files.opens.load(Ordering::Relaxed) > opens);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(files.opens.load(Ordering::Relaxed), opens + 1, "{name}: the original is tried once");

            files.write(LINKED, 0.5);
            session.execute("media.attachProxies", json!({"item": item.0, "path": LINKED})).unwrap();
            proxy_until_original(name, &mut mix, 2 * FRAMES as i64);
        }
    }

    /// The mix does not ask for a drive that is not there in every block. It is heard once the picture finds it.
    #[test]
    fn media_whose_proxy_and_original_are_missing_is_looked_for_once() {
        for which in 0..3 {
            let (mut session, files, item, seq_id) = proxied_playback();
            session.execute("media.attachProxies", json!({"item": item.0, "path": "missing.wav", "force": true})).unwrap();
            session.media.clear();
            files.files.lock().unwrap().remove(ORIGINAL);
            let (name, mut mix) = start(&session, seq_id, item, which);
            mix_any(&mut mix, 0);
            for block in 1..4 {
                assert_eq!(mix_buffer(&mut mix, block * FRAMES as i64, &files), [0.0; FRAMES * CHANNELS], "{name}");
            }

            files.write("missing.wav", -0.25);
            session.media.source_for(&session.project, item, &*files).unwrap();
            assert!(is_proxy(&mix_buffer(&mut mix, 4 * FRAMES as i64, &files)), "{name}: the proxy must play once it is open");
        }
    }

    /// In a browser the bytes of a proxy may not be there yet when its clip starts.
    #[test]
    fn a_proxy_still_being_fetched_as_its_clip_starts_plays_once_it_is_there() {
        for which in 0..3 {
            let (session, files, item, seq_id) = proxied_playback();
            session.media.clear();
            session.media.full_res_source(&session.project, item, &*files).unwrap();
            files.deferred.store(1, Ordering::Relaxed);
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_original(&mix_any(&mut mix, 0)), "{name}: the original stands in for the proxy");

            let started = std::time::Instant::now();
            while !is_proxy(&mix_any(&mut mix, FRAMES as i64)) {
                assert!(started.elapsed() < PATIENCE, "{name}: the proxy must play in the end");
                std::thread::yield_now();
            }
        }
    }

    /// Making media offline ends its sound: the block after it is silent, and waits for nothing to be opened.
    #[test]
    fn the_next_block_is_silent_after_media_is_made_offline() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut mixes = mixes(&session, seq_id, item);
        for (name, mix) in &mut mixes {
            assert!(is_proxy(&mix_buffer(mix, 0, &files)), "{name}: the first block must come from the proxy");
        }

        session.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
        for (name, mix) in &mut mixes {
            assert_eq!(mix_buffer(mix, FRAMES as i64, &files), [0.0; FRAMES * CHANNELS], "{name}: the next block must be silent");
        }
    }

    /// Media linked to a file without sound is silent, as in a sequence: that is no failure to decode.
    #[test]
    fn a_source_without_sound_is_silent() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut mixes = mixes(&session, seq_id, item);
        let picture = GeneratorSource::new(Generator::BlackVideo, 16, 16, Default::default(), filmcraft_time::Tick::from_seconds_f64(1.0));
        session.media.insert(item, Arc::new(picture));
        detach_proxy(&mut session, item);
        for (name, mix) in &mut mixes {
            assert_eq!(mix_buffer(mix, 0, &files), [0.0; FRAMES * CHANNELS], "{name}");
        }
    }

    /// A source whose sound is still being fetched for its first reads, as a file's in a browser is.
    struct Fetched {
        source: SharedSource,
        deferred: AtomicUsize,
        /// The frames asked for since this was last taken.
        asked: &'static AtomicUsize,
    }

    impl MediaSource for Fetched {
        fn info(&self) -> &MediaInfo {
            self.source.info()
        }

        fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            self.source.video_frame(req)
        }

        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
            self.asked.fetch_add(frames, Ordering::Relaxed);
            if fetching(&self.deferred) {
                return Err(MediaError::Io(filmcraft_media::pending::would_block().to_string()));
            }
            self.source.audio(start, frames, sample_rate)
        }
    }

    /// Playback of a proxy whose original opens, but has its first two reads of sound deferred.
    fn fetched_original() -> (Session, Arc<AudioFiles>, ItemId, ItemId, Arc<Fetched>) {
        let (session, files, item, seq_id) = proxied_playback();
        let source = session.media.full_res_source(&session.project, item, &*files).unwrap();
        let original = Arc::new(Fetched { source, deferred: AtomicUsize::new(2), asked: Box::leak(Box::default()) });
        session.media.insert(item, original.clone());
        (session, files, item, seq_id, original)
    }

    #[test]
    fn the_proxy_plays_on_while_the_originals_sound_is_fetched() {
        for which in 0..3 {
            let (mut session, files, item, seq_id, _) = fetched_original();
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            detach_proxy(&mut session, item);
            for block in 1..3 {
                let next = mix_buffer(&mut mix, block * FRAMES as i64, &files);
                assert!(is_proxy(&next), "{name}: the proxy must play on while the original is fetched");
            }
            assert!(is_original(&mix_buffer(&mut mix, 3 * FRAMES as i64, &files)), "{name}: then the original must play");
        }
    }

    /// Effects start with sound from before the block, which costs many blocks' reads: once per change, not in every
    /// block while the original is fetched, nor again as it takes over.
    #[test]
    fn a_clips_effects_start_once_for_a_changed_source() {
        let (mut session, files, item, seq_id, original) = fetched_original();
        let clip = session.active_sequence().unwrap().audio_tracks[0].items[0].id;
        session.execute("effects.apply", json!({"clips": [clip.0], "effect": "highpass"})).unwrap();
        let mut mix = playback_mix(&session, seq_id, RATE);
        mix_buffer(&mut mix, 2 * FRAMES as i64, &files);

        detach_proxy(&mut session, item);
        let mut asked = |block: i64| {
            original.asked.store(0, Ordering::Relaxed);
            mix_buffer(&mut mix, block * FRAMES as i64, &files);
            original.asked.load(Ordering::Relaxed)
        };
        assert!(asked(3) > FRAMES, "the effect starts for the changed source");
        for block in 4..8 {
            assert_eq!(asked(block), FRAMES, "block {block}: the effect goes on");
        }
    }

    /// Do `meanwhile` after the picture began to open the original and before it has it open.
    fn while_the_picture_opens_the_original(session: &Session, item: ItemId, meanwhile: impl FnOnce()) -> SharedSource {
        let slow = AudioFiles::default();
        slow.write(ORIGINAL, 0.25);
        slow.hold(true);
        let (pool, project) = (&session.media, &session.project);
        std::thread::scope(|threads| {
            let picture = threads.spawn(|| pool.source_for(project, item, &slow).unwrap());
            let started = std::time::Instant::now();
            // the picture is first to open it: it would take the mix's open once that is there
            while slow.opens.load(Ordering::Relaxed) == 0 {
                assert!(started.elapsed() < PATIENCE, "the picture must open the original");
                std::thread::yield_now();
            }
            meanwhile();
            slow.hold(false);
            picture.join().unwrap()
        })
    }

    /// The picture follows the change too: it opens the same file at the same time, and the pool keeps the later open.
    #[test]
    fn a_clips_effects_go_on_when_the_picture_opens_the_changed_source_too() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let (mut session, files, item, seq_id) = proxied_playback();
        let clip = session.active_sequence().unwrap().audio_tracks[0].items[0].id;
        session.execute("effects.apply", json!({"clips": [clip.0], "effect": "highpass"})).unwrap();
        session.media.clear();
        session.media.source_for(&session.project, item, &*files).unwrap();
        session.media.register_opener(|name, bytes| {
            let original = || {
                Ok(Arc::new(Fetched { source: filmcraft_media::open_bytes(name, bytes, &[])?, deferred: AtomicUsize::new(0), asked: &ASKED }) as SharedSource)
            };
            (name == ORIGINAL).then(original)
        });
        let mut mix = playback_mix(&session, seq_id, RATE);
        mix_buffer(&mut mix, 2 * FRAMES as i64, &files);

        detach_proxy(&mut session, item);
        let opened = while_the_picture_opens_the_original(&session, item, || {
            let started = std::time::Instant::now();
            while ASKED.load(Ordering::Relaxed) == 0 {
                mix_any(&mut mix, 3 * FRAMES as i64);
                assert!(started.elapsed() < PATIENCE, "the original must play in the end");
            }
        });
        assert!(Arc::ptr_eq(&opened, &session.media.cached(item).unwrap()), "the premise: the pool keeps the picture's open");
        for block in 4..6 {
            ASKED.store(0, Ordering::Relaxed);
            mix_buffer(&mut mix, block * FRAMES as i64, &files);
            assert_eq!(ASKED.load(Ordering::Relaxed), FRAMES, "block {block}: the effect goes on");
        }
    }

    /// A drive can come back between the two opens. The pool then has the file, and its key has not moved.
    #[test]
    fn an_original_the_mix_found_missing_plays_once_the_picture_has_it_open() {
        for which in 0..3 {
            let (mut session, files, item, seq_id) = proxied_playback();
            session.media.clear();
            session.media.source_for(&session.project, item, &*files).unwrap();
            files.files.lock().unwrap().remove(ORIGINAL);
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            detach_proxy(&mut session, item);
            while_the_picture_opens_the_original(&session, item, || {
                let started = std::time::Instant::now();
                while mix_any(&mut mix, FRAMES as i64) != [0.0; FRAMES * CHANNELS] {
                    assert!(started.elapsed() < PATIENCE, "{name}: the mix must find the original missing");
                    std::thread::yield_now();
                }
            });
            assert!(is_original(&mix_buffer(&mut mix, 2 * FRAMES as i64, &files)), "{name}: the original must play once it is open");
        }
    }

    /// Another change comes while the sound of the one before is still being fetched. Nothing names that one any more, so
    /// it is not heard when its sound is there first.
    #[test]
    fn the_proxy_plays_on_when_the_source_changes_again_before_it_is_heard() {
        for which in 0..3 {
            let (mut session, files, item, seq_id, original) = fetched_original();
            original.deferred.store(1, Ordering::Relaxed);
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            detach_proxy(&mut session, item);
            assert!(is_proxy(&mix_buffer(&mut mix, FRAMES as i64, &files)), "{name}: the proxy must play on");
            assert_eq!(original.deferred.load(Ordering::Relaxed), 0, "{name}: the premise: the sound of the first change is there");
            session.media.insert(item, Arc::new(Fetched { source: original.source.clone(), deferred: AtomicUsize::new(2), asked: original.asked }));
            for block in 2..4 {
                assert!(is_proxy(&mix_buffer(&mut mix, block * FRAMES as i64, &files)), "{name}: the proxy must still play on");
            }
            assert!(is_original(&mix_buffer(&mut mix, 4 * FRAMES as i64, &files)), "{name}: then the last source must play");
        }
    }

    /// Another project's items can have the ids of the one before. What still plays until the interface stops it goes on
    /// with its own project and media.
    #[test]
    fn sound_never_plays_into_a_project_opened_after_it_started() {
        for which in 0..3 {
            let (mut session, files, item, seq_id) = proxied_playback();
            let (name, mut mix) = start(&session, seq_id, item, which);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "{name}: the first block must come from the proxy");

            let before = session.media.clone();
            open_other_project(&mut session, &files, 0.5);
            let (_, mut opened) = start(&session, seq_id, item, which);
            assert!(is_original(&mix_any(&mut opened, 0)), "{name}: the premise: the other project has a clip to play there");
            // open where the first mix looks too, so that it would be heard at once
            before.source_for(&session.project, item, &*files).unwrap();
            for block in 1..4 {
                assert!(is_proxy(&mix_buffer(&mut mix, block * FRAMES as i64, &files)), "{name}: the other project's clip must not play");
            }
        }
    }

    /// Whichever way a project is replaced, its media stays open for what still plays it.
    #[test]
    fn sound_goes_on_from_its_own_media_when_its_project_is_replaced() {
        let ways = [
            ("file.newProject", json!({"force": true})),
            ("file.openDemoProject", json!({"force": true})),
            ("file.newProjectFromTemplate", json!({"template": OTHER_PROJECT, "force": true})),
            ("file.closeProject", json!({"force": true})),
        ];
        for (command, params) in ways {
            let (mut session, files, item, seq_id) = proxied_playback();
            let template = filmcraft_format::encode(&session.project, false);
            files.files.lock().unwrap().insert(OTHER_PROJECT.into(), (template, 1));
            let mut mix = playback_mix(&session, seq_id, RATE);
            assert!(is_proxy(&mix_buffer(&mut mix, 0, &files)), "the first block must come from the proxy");

            let (media, project) = (session.media.clone(), session.project.clone());
            session.execute(command, params).unwrap();
            assert!(media.source_if_open(&project, item).is_ok(), "{command}: its media must stay open");
            assert!(is_proxy(&mix_buffer(&mut mix, FRAMES as i64, &files)), "{command}: the next block must come from it");
        }
    }

    /// Scrubbing keeps one stream open, and only moves it: the stream of the project before must not play on in the next.
    #[test]
    fn a_scrub_never_plays_into_a_project_opened_after_it_started() {
        let (mut session, files, ..) = proxied_playback();
        session.prefs.audio.scrub_audio = true;
        let ctx = egui::Context::default();
        let mut app = crate::FilmcraftApp::new(session, &ctx);
        app.fonts_ready = true;
        let output: Arc<Mutex<Option<Fill>>> = Arc::default();
        app.audio = Some(Box::new(Out { fill: output.clone() }));
        let mut now = 0.0;
        let mut move_to = |app: &mut crate::FilmcraftApp, frame: i64| {
            now += 0.02;
            app.session.set_playhead(app.session.sequence_rate().tick_of(frame));
            app.scrub_tick(now, true, false)
        };
        let play = |fill: &mut Fill| {
            let mut buffer = [0.0; FRAMES * CHANNELS];
            fill(&mut buffer, CHANNELS);
            buffer
        };
        // a grain fades in and out, so some of its samples are nothing
        let sounds = |buffer: &[f32], sign: f32| buffer.iter().any(|&sample| sample != 0.0) && buffer.iter().all(|&sample| sample * sign >= 0.0);

        move_to(&mut app, 1);
        assert!(move_to(&mut app, 2), "the premise: a move opens the output");
        // an output that was told to stop calls its mixer until it has closed
        let mut closing = output.lock().unwrap().take().unwrap();
        assert!(sounds(&play(&mut closing), -1.0), "the grain must come from the proxy");
        open_other_project(&mut app.session, &files, 0.5);
        assert!(sounds(&play(&mut closing), -1.0), "the rest of the grain must not come from the other project");

        app.logic_inner(&ctx);
        play(&mut closing);
        assert_eq!(play(&mut closing), [0.0; FRAMES * CHANNELS], "the grain must end once the interface follows the other project");
        assert!(!move_to(&mut app, 0), "the playhead that came with the project was not scrubbed there");
        assert!(move_to(&mut app, 1));
        let mut next = output.lock().unwrap().take().unwrap();
        assert!(sounds(&play(&mut next), 1.0), "the next grain must come from the other project");
    }

    #[test]
    fn same_rate_playback_keeps_proxy_across_unchanged_snapshot() {
        let (session, files, _, seq_id) = proxied_playback();
        let mut mix = playback_mix(&session, seq_id, RATE);
        let first = mix_buffer(&mut mix, 0, &files);
        assert!(is_proxy(&first), "first block must come from the proxy");
        assert!(Arc::ptr_eq(&published(&session), &session.project));
        let second = mix_buffer(&mut mix, FRAMES as i64, &files);
        assert_eq!(first, second);
    }

    #[test]
    fn unequal_rate_playback_switches_new_pulls_after_detaching_proxy() {
        let (mut session, files, item, seq_id) = proxied_playback();
        let mut mix = playback_mix(&session, seq_id, DEVICE_RATE);
        let before = mix_buffer(&mut mix, 0, &files);
        assert!(is_proxy(&before[CHANNELS..]), "first block must come from the proxy");

        detach_proxy(&mut session, item);
        let after = mix_buffer(&mut mix, FRAMES as i64, &files);
        assert!(is_original(&after[CHANNELS..]), "new source pulls must use the original");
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
        assert!(is_proxy(&first[CHANNELS..]), "first block must come from the proxy");
        assert!(Arc::ptr_eq(&published(&session), &session.project));
        let second = mix_buffer(&mut mix, FRAMES as i64, &files);
        let proxy_frame = &first[CHANNELS..2 * CHANNELS];
        let (frames, _) = second.as_chunks::<CHANNELS>();
        assert!(frames.iter().all(|frame| frame.as_slice() == proxy_frame), "an unchanged snapshot must keep the prewarmed proxy");
    }
}
