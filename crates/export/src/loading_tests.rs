//! Exports of media whose bytes are still arriving, as the browser's asynchronous reads deliver
//! them: what a host that steps the export gets, and what a blocking export says.

use std::collections::VecDeque;
use std::sync::Mutex;

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, FrameRequest, Generator, MediaError, MediaInfo, MediaSource, SharedSource, pending};
use filmcraft_project::{SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_time::TICKS_PER_SECOND;

use super::*;
use crate::tests::add_generator;

/// Parts of a source, each a quarter of a second.
const PARTS_PER_SECOND: i64 = 4;

/// A source read like a browser file: a read of parts that are not held fails, marks the request
/// pending and has the parts for the next one. Only the newest `keeps` parts are held, so an
/// export that starts over instead of going on where it was never ends.
struct Arriving {
    inner: SharedSource,
    held: Mutex<VecDeque<i64>>,
    /// 0: nothing ever arrives.
    keeps: usize,
}

impl Arriving {
    /// Ask for the parts of the source from `a` to `b` (seconds).
    fn ask(&self, a: f64, b: f64) -> filmcraft_media::Result<()> {
        let part = |s: f64| (s.max(0.0) * PARTS_PER_SECOND as f64) as i64;
        let mut held = self.held.lock().unwrap();
        let missing: Vec<i64> = (part(a)..=part(b)).filter(|p| !held.contains(p)).collect();
        if missing.is_empty() {
            return Ok(());
        }
        held.extend(missing);
        while held.len() > self.keeps {
            held.pop_front();
        }
        Err(MediaError::Io(pending::would_block().to_string()))
    }
}

impl MediaSource for Arriving {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.ask(req.time.seconds(), req.time.seconds())?;
        self.inner.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        let at = |s: i64| s as f64 / f64::from(sample_rate);
        self.ask(at(start), at(start + frames as i64))?;
        self.inner.audio(start, frames, sample_rate)
    }
}

/// `sources` as [`Arriving`] ones that hold their first `parts` parts from the start.
fn arriving(sources: &SourceMap, parts: i64, keeps: usize) -> SourceMap {
    let mut out = SourceMap::default();
    for (id, inner) in &sources.0 {
        out.0.insert(*id, Arc::new(Arriving { inner: inner.clone(), held: Mutex::new((0..parts).collect()), keeps }) as SharedSource);
    }
    out
}

/// A few seconds of moving picture and sound that depends on what was mixed before it: a reverb
/// and a flanger on one clip, another at a different speed with its pitch kept on a track
/// with a reverb, and a nested sequence with a reverb in it.
fn film() -> (Arc<Project>, ItemId, SourceMap) {
    let rate = FrameRate::FPS_24;
    let effect = |id: &str| filmcraft_project::find_effect(id).unwrap().instance();
    let length = |s: f64| TimeRange::new(Tick::ZERO, Tick::from_seconds_f64(s));
    let mut p = Project::new("film");
    let mut sources = SourceMap::default();
    let mut add = |p: &mut Project, generator: Generator| {
        let g = GeneratorSource::new(generator, 64, 36, rate, Tick(8 * TICKS_PER_SECOND));
        let id = add_generator(p, &g);
        sources.0.insert(id, Arc::new(g));
        id
    };
    let city = add(&mut p, Generator::Demo(DemoScene::CityNight));
    let aurora = add(&mut p, Generator::Demo(DemoScene::Aurora));
    let tone = add(&mut p, Generator::Tone { hz: 330.0, db: -12.0 });
    let settings = SequenceSettings { width: 64, height: 36, frame_rate: rate, ..Default::default() };
    let nested = p.new_sequence("nested", settings.clone(), 0, 1, None);
    let mut inner = p.make_track_item(aurora, TrackKind::Audio, Tick::ZERO, length(4.0), rate).unwrap();
    inner.effects.push(effect("studio_reverb"));
    p.sequence_mut(nested).unwrap().audio_tracks[0].items.push(inner);

    let seq = p.new_sequence("film", settings, 1, 3, None);
    let picture = p.make_track_item(city, TrackKind::Video, Tick::ZERO, length(4.0), rate).unwrap();
    let mut wet = p.make_track_item(city, TrackKind::Audio, Tick::ZERO, length(4.0), rate).unwrap();
    wet.effects.extend([effect("studio_reverb"), effect("flanger")]);
    let mut fast = p.make_track_item(tone, TrackKind::Audio, Tick::ZERO, length(4.0), rate).unwrap();
    (fast.speed, fast.maintain_pitch) = (1.25, true);
    let nest = p.make_track_item(nested, TrackKind::Audio, Tick::ZERO, length(4.0), rate).unwrap();
    let q = p.sequence_mut(seq).unwrap();
    q.video_tracks[0].items.push(picture);
    for (track, clip) in q.audio_tracks.iter_mut().zip([wet, fast, nest]) {
        track.items.push(clip);
    }
    q.audio_tracks[1].effects.push(effect("studio_reverb"));
    (Arc::new(p), seq, sources)
}

type Files = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// An export of the first 3.1 s of [`film`] into memory, and the files it hands over. A video export
/// has sound left to write after its last whole group of frames.
fn to_memory(format: Format, normalize: bool) -> (ExportSettings, Files) {
    let files = Files::default();
    let to = files.clone();
    let mut s = ExportSettings { format, path: format!("film.{}", format.id()), ..Default::default() };
    s.range = Some(TimeRange::new(Tick::ZERO, Tick::from_seconds_f64(3.1)));
    s.effects.loudness = LoudnessNormalization { enabled: normalize, target_lufs: -14.0, true_peak_dbtp: -2.0 };
    s.sink = Some(OutputSink(Arc::new(move |path, data| {
        to.lock().unwrap().push((path.to_string(), data));
        Ok(())
    })));
    (s, files)
}

/// What a finished export left: its files by name, and its report on the sound.
fn finished(files: &Files, progress: &Progress) -> (Vec<(String, Vec<u8>)>, Option<LoudnessReport>) {
    let mut files = std::mem::take(&mut *files.lock().unwrap());
    files.sort();
    (files, *progress.loudness.lock().unwrap())
}

/// Every way an export is written: each has its own encoder or its own steps. (No MXF: it names its
/// contents anew each time, so two of the same film differ.)
const EXPORTS: [(Format, bool); 12] = [
    (Format::Gif, false),
    (Format::PngSequence, false),
    (Format::Wav, false),
    (Format::Wav, true),
    (Format::Aiff, false),
    (Format::Flac, true),
    (Format::Aac, true),
    (Format::Mp3, true),
    (Format::Mjpeg, false),
    (Format::Mjpeg, true),
    (Format::H264, false),
    (Format::H264, true),
];

#[test]
fn media_that_arrives_during_a_stepped_export_leaves_the_same_file() {
    let (p, seq, sources) = film();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(3).build().unwrap();
    for (format, normalize) in EXPORTS {
        let what = format!("{} (normalized: {normalize})", format.label());
        let (settings, files) = to_memory(format, normalize);
        let progress = Progress::default();
        export(&p, seq, &settings, &sources, &progress).unwrap();
        let loaded = finished(&files, &progress);
        // a frame at a time, as in the browser, frames drawn in parallel, and batches that take
        // more than one block of sound
        for (batch, keeps) in [(1, 10), (5, 10), (2 * job::INTERLEAVE + 8, 100)] {
            let late = arriving(&sources, 0, keeps);
            let progress = Progress::default();
            let waits = pool.install(|| {
                let mut job = SteppedExport::new(p.clone(), seq, &settings, &progress).unwrap();
                job.set_batch(batch);
                let mut waits = 0;
                for _ in 0..2000 {
                    match job.step(&late, &progress).unwrap() {
                        Step::Done(_) => return waits,
                        Step::Pending => waits += 1,
                        Step::Progress => {}
                    }
                }
                panic!("{what}: the export does not end");
            });
            assert!(waits > 0, "{what}: nothing was waited for");
            assert!(finished(&files, &progress) == loaded, "{what}, batches of {batch}: another file than with everything loaded");
            assert_eq!(progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed), "{what}");
        }
    }
}

#[test]
fn a_blocking_export_of_media_still_loading_fails_and_leaves_no_file() {
    let (p, seq, sources) = film();
    for (format, normalize) in EXPORTS {
        // from the start, and from a later frame and block on
        for loaded in [0, 5] {
            let (settings, files) = to_memory(format, normalize);
            let result = export(&p, seq, &settings, &arriving(&sources, loaded, 100), &Progress::default());
            let error = result.map(|r| r.path).unwrap_err();
            assert!(matches!(error, ExportError::StillLoading), "{}: {error}", format.label());
            // the stills before the one that could not be drawn stay, as after a cancelled export
            let left = files.lock().unwrap().len();
            assert!(left == 0 || (format.is_image_sequence() && loaded > 0), "{}: {left} files handed over", format.label());
        }
    }
}

#[test]
fn an_export_that_waits_for_media_can_be_cancelled() {
    let (p, seq, sources) = film();
    for (format, normalize) in EXPORTS {
        let (settings, files) = to_memory(format, normalize);
        let (progress, late) = (Progress::default(), arriving(&sources, 0, 0));
        let mut job = SteppedExport::new(p.clone(), seq, &settings, &progress).unwrap();
        for _ in 0..3 {
            assert!(matches!(job.step(&late, &progress).unwrap(), Step::Pending), "{}", format.label());
        }
        progress.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(job.step(&late, &progress), Err(ExportError::Cancelled)), "{}", format.label());
        assert!(files.lock().unwrap().is_empty(), "{}: a file was handed over", format.label());
    }
}

/// Without a temporary file for the mix, as in the browser, every loudness pass mixes the sequence
/// again: each goes on from the block that was loading, and so does the sound that follows.
#[test]
fn loudness_passes_that_mix_live_go_on_from_the_block_that_was_loading() {
    let (p, seq, sources) = film();
    let (settings, _) = to_memory(Format::Wav, true);
    let run = |sources: &SourceMap| {
        let progress = Progress::default();
        let mut audio = audio_out::AudioOut::new(p.clone(), seq, &settings, settings.range.unwrap()).unwrap();
        audio.disable_store();
        let (mut waits, mut sound) = (0, Vec::new());
        for _ in 0..500 {
            match audio.measure_step(&settings, sources, &progress).unwrap() {
                Some(Step::Pending) => waits += 1,
                Some(_) => {}
                None => match audio.pull(audio.out + i64::from(audio.sr), sources) {
                    Some(block) => sound.push(block),
                    None if pending::take() => waits += 1,
                    None => return (waits, sound, audio.loudness),
                },
            }
        }
        panic!("the export does not end");
    };
    let (_, sound, loudness) = run(&sources);
    let (waits, late_sound, late_loudness) = run(&arriving(&sources, 0, 10));
    assert!(waits > 0, "nothing was waited for");
    assert_eq!(late_loudness, loudness);
    assert!(late_sound == sound, "other sound than with everything loaded");
}

/// Playback while media loads mixes silence, and leaves its effects standing there. An export that
/// comes to the same sample goes on from its own.
#[test]
fn an_export_does_not_go_on_from_what_playback_left() {
    let (p, seq, sources) = film();
    let sound = || {
        let (settings, files) = to_memory(Format::Wav, false);
        export(&p, seq, &settings, &sources, &Progress::default()).unwrap();
        std::mem::take(&mut *files.lock().unwrap())
    };
    let alone = sound();
    let q = p.sequence(seq).unwrap();
    let sr = q.settings.sample_rate;
    // up to the end of the export's first block
    let played = filmcraft_render::mixer::mix_graph(&p, q, 0, sr as usize, &arriving(&sources, 0, 0), None);
    assert!(pending::take() && played.channels.iter().flatten().all(|s| *s == 0.0), "played before anything had loaded");
    assert!(sound() == alone, "other sound after playback");
}
