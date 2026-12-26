//! `transcript.generate` options: one channel of a multichannel file, a media range or the
//! sequence In to Out, and merging the result into the existing transcript.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use craft_asr::transcribe::{self as asr, Options, ProgressFn, SpeechError, Transcriber, sample_tick, seconds_tick};
use filmcraft_engine::Session;
use filmcraft_project::{ItemId, Transcript, Word};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

/// Samples per word window (a quarter second at 16 kHz).
const WINDOW: usize = asr::SAMPLE_RATE as usize / 4;

/// A stub recogniser that "hears" a word in every quarter second whose level is above a
/// threshold, at that quarter second's time, so the words show which audio it was given.
struct Ears;

impl Transcriber for Ears {
    fn id(&self) -> String {
        "ears".into()
    }

    fn transcribe(&self, audio: &[f32], _: &Options, _: ProgressFn) -> Result<asr::Transcript, SpeechError> {
        let mut t = asr::Transcript { language: "en".into(), ..Default::default() };
        for (k, w) in audio.chunks(WINDOW).enumerate() {
            let rms = (w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32).sqrt();
            if w.len() == WINDOW && rms > 0.1 {
                let at = (k * WINDOW) as i64;
                let mut word = asr::Word::new(format!("heard{k}"), sample_tick(at + 320), sample_tick(at + 3520));
                word.speaker = Some(0);
                t.words.push(word);
            }
        }
        Ok(t)
    }
}

fn tmp_dir(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("filmcraft-it-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A 2 s stereo WAV: the left channel speaks (a tone) in the first second only, the right
/// channel in the second second only, as a lavalier and a boom on separate channels might.
fn write_two_channel_wav(path: &Path) -> String {
    let rate = 48_000;
    let mut interleaved = Vec::with_capacity(2 * 2 * rate);
    for i in 0..2 * rate {
        let tone = 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin();
        let first_second = i < rate;
        interleaved.push(if first_second { tone } else { 0.0 });
        interleaved.push(if first_second { 0.0 } else { tone });
    }
    std::fs::write(path, filmcraft_engine::previews::write_wav_f32(&interleaved, rate as u32)).unwrap();
    path.to_string_lossy().into_owned()
}

/// A session with the two-channel file imported and the stub recogniser installed.
fn session(dir: &Path) -> (Session, ItemId) {
    let mut s = Session::default();
    let wav = write_two_channel_wav(&dir.join("two-mics.wav"));
    let r = s.execute("file.import", json!({"paths": [wav]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")));
    s.transcriber = Some(Arc::new(Ears));
    (s, item)
}

fn transcript(s: &Session, item: ItemId) -> Transcript {
    (*s.project.transcripts[&item]).clone()
}

fn generate(s: &mut Session, p: Value) -> Value {
    s.execute("transcript.generate", p.clone()).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn midpoint(w: &Word) -> Tick {
    Tick(w.start.0 + (w.end.0 - w.start.0) / 2)
}

#[test]
fn one_channel_of_a_stereo_file_is_transcribed_on_its_own() {
    let dir = tmp_dir("transcribe-channel");
    let (mut s, item) = session(&dir);
    let second = seconds_tick(1.0);

    generate(&mut s, json!({"items": [item.0], "channel": 0}));
    let left = transcript(&s, item);
    generate(&mut s, json!({"items": [item.0], "channel": 1}));
    let right = transcript(&s, item);
    generate(&mut s, json!({"items": [item.0]}));
    let mix = transcript(&s, item);

    assert!(!left.words.is_empty() && !right.words.is_empty(), "each channel carries words");
    assert!(left.words.iter().all(|w| w.end <= second), "channel 0 holds only the first second's words: {:?}", left.words);
    assert!(right.words.iter().all(|w| w.start >= second), "channel 1 holds only the second second's words: {:?}", right.words);
    assert!(mix.words.iter().any(|w| w.end <= second) && mix.words.iter().any(|w| w.start >= second), "the default mix hears both channels: {:?}", mix.words);

    let before = transcript(&s, item);
    let undo = s.history.undo.len();
    assert!(s.execute("transcript.generate", json!({"items": [item.0], "channel": 2})).is_err(), "a stereo file has no third channel");
    assert_eq!(transcript(&s, item), before, "a refused channel leaves the transcript alone");
    assert_eq!(s.history.undo.len(), undo);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_channel_comes_from_the_original_when_a_proxy_has_fewer_channels() {
    let dir = tmp_dir("transcribe-channel-proxy");
    let (mut s, item) = session(&dir);
    // A silent mono proxy as long as the original stands in for it while proxies are on.
    let proxy = dir.join("proxy.wav");
    std::fs::write(&proxy, filmcraft_engine::voiceover::write_wav_f32(&vec![0.0; 2 * 48_000], 48_000)).unwrap();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();

    generate(&mut s, json!({"items": [item.0], "channel": 1}));
    let right = transcript(&s, item);
    assert!(!right.words.is_empty(), "channel 1 is read from the stereo original, not the mono proxy");
    assert!(right.words.iter().all(|w| w.start >= seconds_tick(1.0)), "and holds the original's second channel: {:?}", right.words);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_channel_of_a_missing_original_is_refused_even_with_a_proxy() {
    let dir = tmp_dir("transcribe-channel-missing");
    let (mut s, item) = session(&dir);
    let proxy = dir.join("proxy.wav");
    std::fs::write(&proxy, filmcraft_engine::voiceover::write_wav_f32(&vec![0.0; 2 * 48_000], 48_000)).unwrap();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    s.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    generate(&mut s, json!({"items": [item.0], "channel": 1}));
    let path = dir.join("project.fcproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();

    // Reopened with the original gone, only the proxy can be read.
    std::fs::remove_file(dir.join("two-mics.wav")).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    t.execute("media.toggleProxies", json!({"enabled": true})).unwrap();
    t.transcriber = Some(Arc::new(Ears));
    let before = transcript(&t, item);
    let undo = t.history.undo.len();
    assert!(!before.words.is_empty());
    for p in
        [json!({"items": [item.0], "channel": 1}), json!({"items": [item.0], "channel": 1, "range": {"start": 0, "end": seconds_tick(2.0).0}, "merge": true})]
    {
        assert!(t.execute("transcript.generate", p.clone()).is_err(), "{p}: the original's channel can't be read");
        assert_eq!(transcript(&t, item), before, "{p}: the transcript is not replaced by the slate's silence");
        assert_eq!(t.history.undo.len(), undo);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Bytes that mark a test file whose picture never decodes; the WAV after them is its audio.
const PICTURE_FAILS: &[u8] = b"PICTFAIL";

/// A source whose picture is in a format FilmCraft can't decode yet, while its audio reads.
struct PictureFails(filmcraft_media::SharedSource);

impl filmcraft_media::MediaSource for PictureFails {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, _: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        Err(filmcraft_media::MediaError::Unsupported("a picture format this test makes up".into()))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
}

fn open_picture_fails(_: &str, bytes: Arc<[u8]>) -> Option<filmcraft_media::Result<filmcraft_media::SharedSource>> {
    let wav = bytes.strip_prefix(PICTURE_FAILS)?;
    Some(filmcraft_media::open_bytes("audio.wav", wav.into(), &[]).map(|s| Arc::new(PictureFails(s)) as filmcraft_media::SharedSource))
}

#[test]
fn one_channel_is_read_when_only_the_picture_fails_to_decode() {
    let dir = tmp_dir("transcribe-channel-picture");
    let wav = std::fs::read(write_two_channel_wav(&dir.join("audio.wav"))).unwrap();
    let file = dir.join("picture-fails.bin");
    std::fs::write(&file, [PICTURE_FAILS, &wav].concat()).unwrap();
    let mut s = Session::default();
    s.media.register_opener(filmcraft_media::opener_of(open_picture_fails));
    let r = s.execute("file.import", json!({"paths": [file.to_string_lossy()]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")));
    s.transcriber = Some(Arc::new(Ears));
    // Showing the picture records the item as unreadable, as for a file with an unsupported codec.
    let src = s.media.full_res_source(&s.project, item, &*s.services).unwrap();
    let _ = src.video_frame(filmcraft_media::FrameRequest::full(Tick::ZERO));
    assert!(s.media.offline_status(item).is_some(), "the failed picture is recorded");

    generate(&mut s, json!({"items": [item.0], "channel": 1}));
    let right = transcript(&s, item);
    assert!(!right.words.is_empty(), "the file's audio is still read");
    assert!(right.words.iter().all(|w| w.start >= seconds_tick(1.0)), "from its second channel: {:?}", right.words);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn merging_a_range_keeps_the_words_outside_it_in_one_undo_step_and_survives_reopening() {
    let dir = tmp_dir("transcribe-merge");
    let (mut s, item) = session(&dir);
    // An existing transcript with a word in every quarter second, named by a speaker of its own.
    let old: Vec<Value> = (0..8)
        .map(|k| json!({"text": format!("old{k}"), "start": seconds_tick(k as f64 * 0.25).0, "end": seconds_tick(k as f64 * 0.25 + 0.2).0, "speaker": 0}))
        .collect();
    s.execute("transcript.set", json!({"item": item.0, "transcript": {"language": "en", "speakers": [{"name": "Ann"}], "words": old}})).unwrap();
    let existing = transcript(&s, item);
    let range = TimeRange::from_bounds(seconds_tick(0.5), seconds_tick(1.5));
    let undo = s.history.undo.len();

    let r = generate(&mut s, json!({"items": [item.0], "range": {"start": range.start.0, "end": range.end().0}, "merge": true}));
    let merged = transcript(&s, item);
    merged.check().unwrap();
    assert_eq!(s.history.undo.len(), undo + 1, "the merge is one undo step");
    assert!(r["items"][0]["ranges"].is_array(), "the result names the transcribed ranges: {r}");

    let outside = |t: &Transcript| t.words.iter().filter(|w| !range.contains(midpoint(w))).cloned().collect::<Vec<_>>();
    let inside: Vec<&Word> = merged.words.iter().filter(|w| range.contains(midpoint(w))).collect();
    assert!(!outside(&existing).is_empty(), "the fixture has words on both sides of the range");
    assert_eq!(outside(&merged), outside(&existing), "words outside the range are kept as they were");
    assert!(!inside.is_empty(), "the range was transcribed again");
    assert!(inside.iter().all(|w| !w.text.starts_with("old")), "no old word is left inside the range: {inside:?}");
    assert!(inside.iter().all(|w| w.start >= range.start && w.end <= range.end()), "new words lie in the range, in media time");
    assert!(merged.speakers.iter().any(|sp| sp.name == "Ann"), "the existing speaker keeps its name");

    // Saved and reopened through the app's own path, the merged transcript is unchanged.
    let path = dir.join("merged.fcproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(transcript(&reopened, item), merged, "the merged transcript reopens as saved");

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transcript(&s, item), existing, "one undo restores the transcript before the merge");

    // Without `merge`, the range result replaces the transcript.
    generate(&mut s, json!({"items": [item.0], "range": {"start": range.start.0, "end": range.end().0}}));
    let replaced = transcript(&s, item);
    assert!(!replaced.words.is_empty() && replaced.words.iter().all(|w| range.contains(midpoint(w))), "only the range's words remain: {:?}", replaced.words);
    let _ = std::fs::remove_dir_all(&dir);
}

/// In the background (`wait: false`, the app's Transcribe) one channel of a range, merged into
/// the transcript, is stored when the job finishes, as one undo step, and is the transcript the
/// same call gives when it waits.
#[test]
fn a_background_transcription_of_a_channel_in_a_range_merges_as_a_waiting_one_does() {
    let dir = tmp_dir("transcribe-background-merge");
    let (mut s, item) = session(&dir);
    let old: Vec<Value> = (0..8)
        .map(|k| json!({"text": format!("old{k}"), "start": seconds_tick(k as f64 * 0.25).0, "end": seconds_tick(k as f64 * 0.25 + 0.2).0, "speaker": 0}))
        .collect();
    s.execute("transcript.set", json!({"item": item.0, "transcript": {"language": "en", "speakers": [{"name": "Ann"}], "words": old}})).unwrap();
    let range = TimeRange::from_bounds(seconds_tick(0.5), seconds_tick(1.5));
    let p = json!({"items": [item.0], "channel": 1, "range": {"start": range.start.0, "end": range.end().0}, "merge": true});
    generate(&mut s, p.clone());
    let waited = transcript(&s, item);
    s.execute("edit.undo", json!({})).unwrap();
    let before = transcript(&s, item);
    assert_ne!(waited, before, "the waiting call changed the transcript");
    let undo = s.history.undo.len();

    let mut background = p;
    background["wait"] = json!(false);
    let r = generate(&mut s, background);
    assert!(r["job"].is_u64(), "a background job: {r}");
    for _ in 0..1000 {
        if filmcraft_engine::transcript::running_job(&s).is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        // a headless session stores a finished job before its next command
        let _ = s.execute("transcript.inspect", json!({}));
    }
    assert!(filmcraft_engine::transcript::running_job(&s).is_none(), "the job finished");
    assert_eq!(transcript(&s, item), waited, "the background result is the waiting call's");
    assert_eq!(s.history.undo.len(), undo + 1, "stored as one undo step");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn in_to_out_transcribes_the_media_the_marks_show() {
    let dir = tmp_dir("transcribe-in-out");
    let (mut s, item) = session(&dir);
    s.transcriber = None;
    s.execute("file.newSequenceFromClip", json!({"items": [item.0]})).unwrap();
    s.transcriber = Some(Arc::new(Ears));
    // The clip shows media 0.5 s..2 s from sequence time 1 s; In to Out covers sequence time
    // 1.5 s..2 s, which is media 1 s..1.5 s.
    let fd = s.sequence_rate().frame_duration();
    s.edit_sequence("Arrange", |q, _, _| {
        let clip = &mut q.audio_tracks[0].items[0];
        clip.start = seconds_tick(1.0);
        clip.source_in = seconds_tick(0.5);
        clip.duration = seconds_tick(1.5);
        q.mark_in = Some(seconds_tick(1.5));
        q.mark_out = Some(seconds_tick(2.0) - fd);
        Ok(())
    })
    .unwrap();
    let shown = TimeRange::from_bounds(seconds_tick(1.0), seconds_tick(1.5));

    generate(&mut s, json!({"inOut": true, "channel": 1}));
    let t = transcript(&s, item);
    assert!(!t.words.is_empty(), "the right channel speaks in that media");
    assert!(t.words.iter().all(|w| w.start >= shown.start && w.end <= shown.end()), "only the media between In and Out: {:?}", t.words);

    generate(&mut s, json!({"inOut": true, "channel": 0}));
    assert!(transcript(&s, item).words.is_empty(), "the left channel is silent in that media");

    s.edit_sequence("Clear marks", |q, _, _| {
        q.mark_in = None;
        q.mark_out = None;
        Ok(())
    })
    .unwrap();
    assert!(s.execute("transcript.generate", json!({"inOut": true})).is_err(), "In to Out needs a mark");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `transcript.plan` plans the items `transcript.generate` transcribes: for In to Out, the media
/// of the clips between the marks, not the Project panel selection.
#[test]
fn in_to_out_is_planned_for_the_media_it_transcribes() {
    let dir = tmp_dir("plan-in-out");
    let (mut s, shown) = session(&dir);
    s.transcriber = None;
    s.execute("file.newSequenceFromClip", json!({"items": [shown.0]})).unwrap();
    let other = write_two_channel_wav(&dir.join("other.wav"));
    let other = s.execute("file.import", json!({"paths": [other]})).unwrap()["items"][0].as_u64().unwrap();
    s.transcriber = Some(Arc::new(Ears));
    s.edit_sequence("Mark", |q, _, _| {
        q.mark_in = Some(Tick::ZERO);
        q.mark_out = Some(seconds_tick(1.0));
        Ok(())
    })
    .unwrap();
    s.state.project_selection = vec![ItemId(other)];

    let items = |r: &Value| r["items"].as_array().unwrap().iter().map(|i| i["item"].as_u64().unwrap()).collect::<Vec<_>>();
    for (p, expected) in [(json!({"inOut": true}), shown.0), (json!({"inOut": true, "items": [shown.0]}), shown.0), (json!({}), other)] {
        let plan = s.execute("transcript.plan", p.clone()).unwrap();
        let made = generate(&mut s, p.clone());
        assert_eq!(items(&plan), [expected], "{p}: {plan}");
        assert_eq!(items(&plan), items(&made), "{p}: planned and transcribed");
        assert_eq!(plan["selectedItemCount"], 1, "{p}: {plan}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Project panel selection with no media in it (the sequence itself, selected to open it) is not
/// something to transcribe, so `transcript.generate` reads the open sequence as it does with
/// nothing selected, and `transcript.plan` plans the same items.
#[test]
fn a_selected_sequence_transcribes_the_open_sequence() {
    let dir = tmp_dir("selected-sequence");
    let (mut s, shown) = session(&dir);
    s.transcriber = None;
    let seq = s.execute("file.newSequenceFromClip", json!({"items": [shown.0]})).unwrap()["sequence"].as_u64().unwrap();
    s.transcriber = Some(Arc::new(Ears));
    s.state.project_selection = vec![ItemId(seq)];

    let items = |r: &Value| r["items"].as_array().unwrap().iter().map(|i| i["item"].as_u64().unwrap()).collect::<Vec<_>>();
    let plan = s.execute("transcript.plan", json!({})).unwrap();
    let made = generate(&mut s, json!({}));
    assert_eq!(items(&plan), [shown.0], "the open sequence's media: {plan}");
    assert_eq!(items(&plan), items(&made), "planned and transcribed");
    let _ = std::fs::remove_dir_all(&dir);
}
