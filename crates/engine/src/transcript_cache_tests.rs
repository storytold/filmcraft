//! Settings ▸ Media Analysis & Transcription ▸ Cache analysis results for re-use: a file
//! transcribed in one project is not transcribed again in another (`crate::transcript_cache`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;
use craft_asr::transcribe::{Options, ProgressFn, SpeechError, Transcriber};
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_time::Tick;

/// A recogniser that counts its runs and hears "Hello there." in any audio.
struct Counting {
    id: String,
    runs: AtomicUsize,
}

impl Transcriber for Counting {
    fn id(&self) -> String {
        self.id.clone()
    }
    fn transcribe(&self, _: &[f32], opts: &Options, _: ProgressFn) -> Result<craft_asr::transcribe::Transcript, SpeechError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let sec = Tick::from_seconds_f64;
        let mut t = Transcript { language: opts.language.clone().unwrap_or_else(|| "en".into()), source: self.id.clone(), ..Default::default() };
        t.words = vec![Word::new("Hello", sec(0.2), sec(0.5)), Word::new("there.", sec(0.6), sec(1.0))];
        Ok(crate::transcript::to_asr(t))
    }
}

/// Two seconds of a quiet tone (the recogniser ignores the audio; the file needs some).
fn write_wav(path: &Path, pitch: f32) -> String {
    let samples: Vec<f32> = (0..96_000).map(|i| 0.1 * (i as f32 * pitch / 48_000.0 * std::f32::consts::TAU).sin()).collect();
    std::fs::write(path, crate::voiceover::write_wav_f32(&samples, 48_000)).unwrap();
    path.to_string_lossy().into_owned()
}

/// A new project whose media cache is in `cache`, with a counting recogniser for `model`.
fn project(cache: &Path, model: &str) -> (Session, Arc<Counting>) {
    let mut s = Session::default();
    s.execute("prefs.set", json!({"key": "mediaCache.location", "value": cache.to_string_lossy()})).unwrap();
    let rec = Arc::new(Counting { id: model.into(), runs: AtomicUsize::new(0) });
    s.transcriber = Some(rec.clone());
    (s, rec)
}

fn import(s: &mut Session, file: &str) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")))
}

fn generate(s: &mut Session, item: ItemId, extra: Value) -> Value {
    let mut p = json!({"items": [item.0]});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    s.execute("transcript.generate", p).unwrap()
}

/// The cached transcript files.
fn entries(cache: &Path) -> Vec<PathBuf> {
    let dir = crate::transcript_cache::dir(&cache.join(crate::settings::CUSTOM_CACHE_FOLDER));
    let mut v: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

#[test]
fn another_project_reuses_the_transcript_without_running_the_recogniser() {
    let dir = tmp_dir("transcript-cache-reuse");
    let cache = dir.join("cache");
    std::fs::create_dir_all(dir.join("a")).unwrap();
    let file = write_wav(&dir.join("a").join("Interview.wav"), 440.0);

    let (mut first, rec) = project(&cache, "whisper-base");
    let item = import(&mut first, &file);
    let r = generate(&mut first, item, json!({}));
    assert_eq!(rec.runs.load(Ordering::SeqCst), 1);
    assert_eq!(r["cached"], json!([]), "nothing to reuse yet: {r}");
    assert_eq!(entries(&cache).len(), 1, "the result went into the media cache");

    // A second project imports a copy of the file from another folder.
    std::fs::create_dir_all(dir.join("b")).unwrap();
    let copy = dir.join("b").join("Interview copy.wav");
    std::fs::copy(&file, &copy).unwrap();
    let (mut second, rec2) = project(&cache, "whisper-base");
    let item2 = import(&mut second, &copy.to_string_lossy());
    let r = generate(&mut second, item2, json!({}));
    assert_eq!(rec2.runs.load(Ordering::SeqCst), 0, "the recogniser ran again: {r}");
    assert_eq!(r["cached"], json!([item2.0]));
    assert_eq!(second.project.transcripts[&item2], first.project.transcripts[&item]);
    assert_eq!(r["items"][0]["source"], "whisper-base", "the result still names the model");
    // It is an ordinary transcript of the second project: saved, reopened, one undo step.
    let path = dir.join("b").join("Second.fcproj");
    second.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(reopened.project.transcripts[&item2], second.project.transcripts[&item2]);
    second.execute("edit.undo", json!({})).unwrap();
    assert!(second.project.transcripts.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn another_model_language_option_or_file_content_is_transcribed_again() {
    let dir = tmp_dir("transcript-cache-miss");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut first, _) = project(&cache, "whisper-base");
    let item = import(&mut first, &file);
    generate(&mut first, item, json!({"language": "en"}));

    let runs = |model: &str, extra: Value| {
        let (mut s, rec) = project(&cache, model);
        let item = import(&mut s, &file);
        let r = generate(&mut s, item, extra);
        (rec.runs.load(Ordering::SeqCst), r["cached"].clone())
    };
    assert_eq!(runs("whisper-base", json!({"language": "en"})), (0, json!([item.0])), "the same request reuses it");
    assert_eq!(runs("whisper-small", json!({"language": "en"})).0, 1, "another model");
    assert_eq!(runs("whisper-base", json!({"language": "fr"})).0, 1, "another language");
    assert_eq!(runs("whisper-base", json!({"language": "auto"})).0, 1, "auto-detect is not English");
    assert_eq!(runs("whisper-base", json!({"language": "en", "diarize": false})).0, 1, "without speaker labels");
    // The same name and size with other sound in it.
    write_wav(&dir.join("Take.wav"), 660.0);
    assert_eq!(runs("whisper-base", json!({"language": "en"})).0, 1, "another file content");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn in_the_project_neither_reads_nor_writes_the_cache() {
    let dir = tmp_dir("transcript-cache-project");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    for _ in 0..2 {
        let (mut s, rec) = project(&cache, "whisper-base");
        s.execute("prefs.set", json!({"key": "mediaAnalysis.cacheResults", "value": "project"})).unwrap();
        let item = import(&mut s, &file);
        let r = generate(&mut s, item, json!({}));
        assert_eq!((rec.runs.load(Ordering::SeqCst), r["cached"].clone()), (1, json!([])));
    }
    assert!(entries(&cache).is_empty(), "{:?}", entries(&cache));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_entry_is_transcribed_again_and_delete_clears_the_cache() {
    let dir = tmp_dir("transcript-cache-damaged");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let fresh_runs = || {
        let (mut s, rec) = project(&cache, "whisper-base");
        let item = import(&mut s, &file);
        generate(&mut s, item, json!({}));
        (s, rec.runs.load(Ordering::SeqCst))
    };
    assert_eq!(fresh_runs().1, 1);
    let entry = entries(&cache).pop().unwrap();
    let sound = std::fs::read(&entry).unwrap();
    let truncated = sound[..sound.len() / 2].to_vec();
    let mut bad_word = serde_json::from_slice::<Value>(&sound).unwrap();
    bad_word["transcript"]["words"][0]["text"] = json!("");
    let mut other_version = serde_json::from_slice::<Value>(&sound).unwrap();
    other_version["version"] = json!(99);
    // Transcript fields have serde defaults; a cache entry without its words is still a miss.
    let mut no_words = serde_json::from_slice::<Value>(&sound).unwrap();
    no_words["transcript"].as_object_mut().unwrap().remove("words");
    for damaged in [truncated, serde_json::to_vec(&bad_word).unwrap(), serde_json::to_vec(&other_version).unwrap(), serde_json::to_vec(&no_words).unwrap()] {
        std::fs::write(&entry, damaged).unwrap();
        assert_eq!(fresh_runs().1, 1, "a damaged entry was used");
        assert_eq!(fresh_runs().1, 0, "the damaged entry was not replaced");
    }
    // An entry over the size cap is not read at all.
    std::fs::File::options().write(true).open(&entry).unwrap().set_len(crate::transcript_cache::MAX_ENTRY_BYTES + 1).unwrap();
    assert_eq!(fresh_runs().1, 1, "an oversized entry was used");

    // Media Cache ▸ Delete… removes cached transcripts too.
    let (mut s, _) = fresh_runs();
    assert!(!entries(&cache).is_empty());
    let r = s.execute("mediaCache.clean", json!({})).unwrap();
    assert!(entries(&cache).is_empty(), "{r}");
    assert_eq!(fresh_runs().1, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file that changed on disk after the project opened it is transcribed from the source the
/// project still holds, so nothing is cached under the new file's identity until the change is
/// picked up (`media.refreshChanged`, as the app does on its own).
#[test]
fn a_changed_file_is_cached_only_once_the_project_reopens_it() {
    let dir = tmp_dir("transcript-cache-changed");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &file);
    s.execute("media.refreshChanged", json!({})).unwrap();
    // Same name and size, other sound. A later modification time set outright, so the change is
    // seen whatever the file system's timestamp resolution.
    let take = dir.join("Take.wav");
    write_wav(&take, 660.0);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&take).unwrap().set_modified(later).unwrap();
    let r = generate(&mut s, item, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), r["cached"].clone()), (1, json!([])));
    assert!(entries(&cache).is_empty(), "cached under an identity the audio did not come from");
    let r = s.execute("media.refreshChanged", json!({})).unwrap();
    assert_eq!(r["refreshed"], json!([item.0]));
    generate(&mut s, item, json!({}));
    assert_eq!(entries(&cache).len(), 1, "the reopened file is cached");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Audio from an attached proxy may differ from the original, so a transcript made with proxies
/// on is not stored under the original's key; with them off it is.
#[test]
fn a_transcript_made_from_proxy_audio_is_not_cached() {
    use filmcraft_media::DemoScene;
    let dir = tmp_dir("transcript-cache-proxy");
    let cache = dir.join("cache");
    let original = dir.join("a.mov");
    crate::media_test_util::make_movie(&original, DemoScene::Aurora, 64, 36, 48);
    let proxy = dir.join("a-proxy.mov");
    crate::media_test_util::make_movie(&proxy, DemoScene::Plasma, 32, 18, 48);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &original.to_string_lossy());
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    generate(&mut s, item, json!({}));
    assert_eq!(rec.runs.load(Ordering::SeqCst), 1);
    assert!(entries(&cache).is_empty(), "a proxy's transcript went into the cache");
    s.execute("media.toggleProxies", json!({"enabled": false})).unwrap();
    generate(&mut s, item, json!({}));
    assert_eq!(entries(&cache).len(), 1);
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    let r = generate(&mut s, item, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), r["cached"].clone()), (3, json!([])));
    s.execute("media.toggleProxies", json!({"enabled": false})).unwrap();
    let r = generate(&mut s, item, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), r["cached"].clone()), (3, json!([item.0])));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stale proxy is not read: the monitors and this whole-item mix read the original again. So a
/// transcript made with proxies on while the proxy is stale is the file's own audio: unlike a
/// current proxy's ([`a_transcript_made_from_proxy_audio_is_not_cached`]) it may be cached under
/// the file's identity and reused.
#[test]
fn a_transcript_made_while_a_proxy_is_stale_is_cached() {
    use filmcraft_media::DemoScene;
    let dir = tmp_dir("transcript-cache-stale-proxy");
    let cache = dir.join("cache");
    let original = dir.join("a.mov");
    crate::media_test_util::make_movie(&original, DemoScene::Aurora, 64, 36, 48);
    let proxy = dir.join("a-proxy.mov");
    crate::media_test_util::make_movie(&proxy, DemoScene::Plasma, 32, 18, 48);
    let replacement = dir.join("b.mov");
    crate::media_test_util::make_movie(&replacement, DemoScene::CityNight, 48, 28, 48);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &original.to_string_lossy());
    s.execute("media.refreshChanged", json!({})).unwrap();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    // The original is replaced on disk and read again: the proxy is stale and stands down.
    std::fs::copy(&replacement, &original).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert!(s.execute("media.status", json!({"item": item.0})).unwrap()[0]["proxy"]["stale"].as_bool().unwrap(), "the proxy is stale");
    let r = generate(&mut s, item, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), r["cached"].clone()), (1, json!([])), "transcribed once, from the file it reads now");
    assert_eq!(entries(&cache).len(), 1, "the original's own audio may fill the cache");
    let r = generate(&mut s, item, json!({}));
    assert_eq!((rec.runs.load(Ordering::SeqCst), r["cached"].clone()), (1, json!([item.0])), "the cached transcript is reused while the proxy stays stale");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file written over by one that won't open, behind an item with a proxy: the proxy is stale and
/// the item reads the source the project opened on the old file, so the new bytes it reads through
/// that file's index are cached under no identity
/// ([`a_changed_file_is_cached_only_once_the_project_reopens_it`] on the watcher's other path).
#[test]
fn a_file_replaced_by_one_that_wont_open_is_not_cached_from_the_old_decoder() {
    use filmcraft_media::DemoScene;
    let dir = tmp_dir("transcript-cache-unreadable-replacement");
    let cache = dir.join("cache");
    let original = dir.join("a.mov");
    crate::media_test_util::make_movie(&original, DemoScene::Aurora, 64, 36, 48);
    let proxy = dir.join("a-proxy.mov");
    crate::media_test_util::make_movie(&proxy, DemoScene::Plasma, 32, 18, 48);
    let (mut s, _) = project(&cache, "whisper-base");
    let item = import(&mut s, &original.to_string_lossy());
    s.execute("media.refreshChanged", json!({})).unwrap();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    // The same bytes with the movie's index box renamed to a free box: it no longer opens, and the
    // samples sit where the decoder opened on the old file looks for them.
    let mut bytes = std::fs::read(&original).unwrap();
    let at = bytes.windows(4).position(|w| w == b"moov").unwrap();
    bytes[at..at + 4].copy_from_slice(b"free");
    std::fs::write(&original, &bytes).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&original).unwrap().set_modified(later).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]), "the file won't open");
    assert!(s.execute("media.status", json!({"item": item.0})).unwrap()[0]["proxy"]["stale"].as_bool().unwrap(), "the proxy is stale");
    let _ = s.execute("transcript.generate", json!({"items": [item.0]}));
    assert!(entries(&cache).is_empty(), "cached under an identity the audio did not come from");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file that went missing while the project used it plays the offline slate's silence until the
/// item is refreshed, even once the file is back. A transcript of that silence is kept in the
/// project, never stored under the file's identity for other projects to reuse.
#[test]
fn a_transcript_of_the_offline_slate_is_not_cached_when_the_file_returns() {
    let dir = tmp_dir("transcript-cache-slate");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let away = dir.join("Take.wav.away");
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &file);
    std::fs::rename(&file, &away).unwrap();
    // As when the project is opened while the file is missing: the pool opens it afresh.
    s.media.remove(item);
    assert!(s.source(item).is_some());
    assert!(s.media.offline_status(item).is_some(), "the pool opened the slate");
    std::fs::rename(&away, &file).unwrap();
    // The slate's silence is refused, not transcribed: the item is offline until it is refreshed.
    let e = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap_err();
    assert!(e.to_string().contains("offline"), "{e}");
    assert_eq!(rec.runs.load(Ordering::SeqCst), 0);
    assert!(!s.project.transcripts.contains_key(&item));
    assert!(entries(&cache).is_empty(), "the slate's silence was cached under the file's identity");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The item's file as decoded, except that each audio read reports itself deferred, as a web read
/// of bytes the host is still fetching does.
struct Deferred(filmcraft_media::SharedSource);

impl filmcraft_media::MediaSource for Deferred {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.0.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        filmcraft_media::pending::mark();
        self.0.audio(start, frames, sample_rate)
    }
}

/// Audio read while the host was still fetching the file is refused (it may be incomplete) and not
/// stored, and the deferral stays flagged for the caller that retries; the same file read in full
/// is stored.
#[test]
fn a_transcript_of_a_deferred_read_is_not_cached() {
    let dir = tmp_dir("transcript-cache-deferred");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &file);
    let src = s.source(item).unwrap();
    s.media.insert_keyed(item, String::new(), Arc::new(Deferred(src)));
    let e = s.execute("transcript.generate", json!({"items": [item.0]})).unwrap_err();
    assert!(e.to_string().contains("still loading"), "{e}");
    assert!(filmcraft_media::pending::take(), "the deferral is still flagged for the caller");
    assert_eq!(rec.runs.load(Ordering::SeqCst), 0);
    assert!(!s.project.transcripts.contains_key(&item));
    assert!(entries(&cache).is_empty(), "a deferred read's transcript was cached");
    s.media.remove(item);
    generate(&mut s, item, json!({}));
    assert_eq!(entries(&cache).len(), 1, "the file read in full is cached");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A channel, a range or a merge read while the host is still fetching the file is refused: the
/// pool's stand-in would otherwise be spliced into the transcript or replace it. The transcript
/// stays as it was and the deferral stays flagged for the caller that retries.
#[test]
fn a_deferred_read_refuses_a_channel_range_or_merge() {
    let dir = tmp_dir("transcript-deferred-partial");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut s, _) = project(&dir.join("cache"), "whisper-base");
    let item = import(&mut s, &file);
    generate(&mut s, item, json!({}));
    let before = s.project.transcripts.get(&item).cloned().unwrap();
    let src = s.source(item).unwrap();
    s.media.insert_keyed(item, String::new(), Arc::new(Deferred(src)));
    for extra in [json!({"channel": 0}), json!({"range": {"start": 0, "end": Tick::from_seconds_f64(1.0).0}}), json!({"merge": true})] {
        let mut p = json!({"items": [item.0]});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = s.execute("transcript.generate", p);
        assert!(r.is_err(), "{extra} transcribed a deferred read: {r:?}");
        assert!(filmcraft_media::pending::take(), "{extra}: the deferral is still flagged for the caller");
        assert!(Arc::ptr_eq(&before, s.project.transcripts.get(&item).unwrap()), "{extra} changed the transcript");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A deferral flagged before the run belongs to whoever set it: a channel of a readable file is
/// still transcribed, and the earlier flag is left set for its caller.
#[test]
fn an_earlier_deferral_neither_refuses_a_readable_channel_nor_is_lost() {
    let dir = tmp_dir("transcript-earlier-pending");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut s, rec) = project(&dir.join("cache"), "whisper-base");
    let item = import(&mut s, &file);
    filmcraft_media::pending::mark();
    let r = s.execute("transcript.generate", json!({"items": [item.0], "channel": 0}));
    let r = r.unwrap_or_else(|e| panic!("an earlier deferral refused a readable channel: {e}"));
    assert_eq!(r["items"][0]["item"], json!(item.0), "{r}");
    assert_eq!(rec.runs.load(Ordering::SeqCst), 1);
    assert!(s.project.transcripts.get(&item).is_some_and(|t| !t.words.is_empty()), "{r}");
    assert!(filmcraft_media::pending::take(), "the earlier deferral is still flagged for its caller");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A recording that is silent throughout is the file's own audio, not a placeholder.
#[test]
fn a_silent_recording_is_cached() {
    let dir = tmp_dir("transcript-cache-silent");
    let cache = dir.join("cache");
    let file = dir.join("Room tone.wav");
    std::fs::write(&file, crate::voiceover::write_wav_f32(&[0.0; 96_000], 48_000)).unwrap();
    let (mut s, _) = project(&cache, "whisper-base");
    let item = import(&mut s, &file.to_string_lossy());
    generate(&mut s, item, json!({}));
    assert_eq!(entries(&cache).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A recogniser whose transcript is too large to read back from the cache.
struct Oversized;

impl Transcriber for Oversized {
    fn id(&self) -> String {
        "whisper-base".into()
    }
    fn transcribe(&self, _: &[f32], _: &Options, _: ProgressFn) -> Result<craft_asr::transcribe::Transcript, SpeechError> {
        let text = "a".repeat(crate::transcript_cache::MAX_ENTRY_BYTES as usize + 1);
        let sec = Tick::from_seconds_f64;
        Ok(crate::transcript::to_asr(Transcript {
            language: "en".into(),
            source: self.id(),
            words: vec![Word::new(text, sec(0.2), sec(0.5))],
            ..Default::default()
        }))
    }
}

/// An entry too large for the cache's reader is refused before anything is written, so the entry
/// already stored under that name stays readable.
#[test]
fn storing_an_entry_too_large_to_read_back_keeps_the_stored_one() {
    use crate::transcript_cache::{Key, MAX_ENTRY_BYTES, load, store};
    let dir = tmp_dir("transcript-cache-store-cap");
    let key = Key {
        identity: filmcraft_project::MediaIdentity { size: 96_044, fingerprint: 7 },
        duration: Tick::from_seconds_f64(2.0).0,
        model: "whisper-base".into(),
        language: None,
        diarize: false,
        max_speakers: 0,
        initial_prompt: None,
        preserve_fillers: true,
        neural_vad: true,
        forced_aligner: true,
        neural_diarizer: true,
    };
    let sec = Tick::from_seconds_f64;
    let small = Transcript { language: "en".into(), source: "whisper-base".into(), words: vec![Word::new("Hello", sec(0.2), sec(0.5))], ..Default::default() };
    store(&dir, &key, &small).unwrap();
    let mut large = small.clone();
    large.words[0].text = "a".repeat(MAX_ENTRY_BYTES as usize + 1);
    assert!(store(&dir, &key, &large).is_err());
    assert_eq!(load(&dir, &key), Some(small));
    let _ = std::fs::remove_dir_all(&dir);
}

/// When the cache refuses a transcript as too large, `transcript.generate` still succeeds and the
/// project keeps the transcript.
#[test]
fn a_transcript_too_large_for_the_cache_is_kept_in_the_project() {
    let dir = tmp_dir("transcript-cache-oversized");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut s, _) = project(&cache, "whisper-base");
    s.transcriber = Some(Arc::new(Oversized));
    let item = import(&mut s, &file);
    generate(&mut s, item, json!({}));
    let kept = s.project.transcripts.get(&item).expect("the project keeps its transcript");
    assert!(kept.words[0].text.len() as u64 > crate::transcript_cache::MAX_ENTRY_BYTES);
    assert!(entries(&cache).is_empty(), "an entry the reader refuses was written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A transcript of one channel, of a range or merged into the existing one is not the file's
/// transcript: it neither comes from the media cache nor goes into it.
#[test]
fn a_channel_range_or_merge_neither_reuses_nor_fills_the_cache() {
    let dir = tmp_dir("transcript-cache-partial");
    let cache = dir.join("cache");
    let file = write_wav(&dir.join("Take.wav"), 440.0);
    let (mut s, rec) = project(&cache, "whisper-base");
    let item = import(&mut s, &file);
    let partial = [json!({"channel": 0}), json!({"range": {"start": 0, "end": Tick::from_seconds_f64(1.0).0}}), json!({"merge": true})];
    for extra in &partial {
        generate(&mut s, item, extra.clone());
        assert!(entries(&cache).is_empty(), "{extra} was cached");
    }
    // the whole file goes in; a channel, a range or a merge after that still runs the recogniser
    let r = generate(&mut s, item, json!({}));
    assert_eq!((r["cached"].clone(), entries(&cache).len()), (json!([]), 1));
    for extra in &partial {
        let before = rec.runs.load(Ordering::SeqCst);
        let r = generate(&mut s, item, extra.clone());
        assert_eq!(r["cached"], json!([]), "{extra} came from the cache");
        assert!(rec.runs.load(Ordering::SeqCst) > before, "{extra} did not run the recogniser");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
