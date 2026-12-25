//! A transcode that lost pictures or sound of its source never takes the source's place.

use std::path::Path;
use std::sync::Arc;

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{DemoScene, FrameRequest, Generator, MediaError, MediaSource, SharedSource};
use filmcraft_project::{ItemId, MediaRef};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::{frame_rgba, make_movie, session_with, tmp_dir};

/// Overwrite the `icpf` frame marker of picture `n` of a ProRes movie: that picture alone no
/// longer decodes.
fn damage_picture(movie: &Path, n: usize) {
    let mut bytes = std::fs::read(movie).unwrap();
    let at = bytes.windows(4).enumerate().filter(|(_, w)| w == b"icpf").map(|(i, _)| i).nth(n).unwrap();
    bytes[at..at + 4].fill(0);
    std::fs::write(movie, bytes).unwrap();
}

fn media_file(s: &Session, item: ItemId) -> String {
    match &s.project.item(item).unwrap().as_media().unwrap().media {
        MediaRef::File { path } => path.clone(),
        MediaRef::Generator(_) => panic!("file media"),
    }
}

/// The result of the only job, once it has finished and its outputs are applied.
fn job_result(s: &mut Session) -> Value {
    while s.jobs.iter().any(|j| j.result.lock().unwrap().is_none()) {
        std::thread::yield_now();
    }
    crate::proxies::poll(s);
    s.execute("jobs.list", json!({})).unwrap()[0]["result"].clone()
}

fn warned(result: &Value, name: &str) -> bool {
    result["warnings"].as_array().is_some_and(|w| w.iter().filter_map(Value::as_str).any(|w| w.starts_with(name) && w.contains("0.25 s")))
}

#[test]
fn an_ingest_transcode_that_lost_a_picture_leaves_the_clip_on_its_original() {
    let root = tmp_dir("ingest-transcode-loss");
    let (damaged, healthy) = (root.join("damaged.mov"), root.join("healthy.mov"));
    make_movie(&damaged, DemoScene::Aurora, 160, 90, 12);
    make_movie(&healthy, DemoScene::Dunes, 160, 90, 12);
    damage_picture(&damaged, 6);
    let mut s = Session::default();
    let dest = root.join("Ingested");
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "transcode", "destination": dest, "preset": "prores_lt"})).unwrap();
    let r = s.execute("file.import", json!({"paths": [damaged, healthy]})).unwrap();
    let [bad, good] = [0, 1].map(|k| ItemId(r["items"][k].as_u64().unwrap()));
    let result = job_result(&mut s);

    assert_eq!(Path::new(&media_file(&s, bad)), damaged, "the clip was switched to a copy with a black picture: {result}");
    assert!(!dest.join("damaged.mov").exists(), "the incomplete copy is removed");
    assert!(warned(&result, "damaged.mov"), "{result}");
    assert_eq!(Path::new(&media_file(&s, good)), dest.join("healthy.mov"), "the other clip is transcoded all the same: {result}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_proxy_that_lost_a_picture_is_kept_and_says_so() {
    let root = tmp_dir("proxy-loss");
    let movie = root.join("damaged.mov");
    make_movie(&movie, DemoScene::Aurora, 160, 90, 12);
    damage_picture(&movie, 6);
    let (mut s, items, _) = session_with(&[&movie]);
    s.execute("media.createProxies", json!({"items": [items[0].0], "wait": true})).unwrap();
    let result = job_result(&mut s);
    assert!(warned(&result, "damaged.mov"), "{result}");
    assert!(s.project.item(items[0]).unwrap().as_media().unwrap().proxy.is_some(), "{result}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// The clip shows the same frames from the whole copy as from its original (which starts before
/// the used range, so a shift of its media time would show), and a
/// clip of the same file name keeps its own copy.
#[test]
fn consolidate_copies_a_clip_whole_when_its_trimmed_copy_would_lose_a_picture() {
    let root = tmp_dir("consolidate-loss");
    let folders = ["A", "B"].map(|n| root.join(n));
    let [movie, namesake] = folders.map(|d| {
        std::fs::create_dir_all(&d).unwrap();
        d.join("take.mov")
    });
    make_movie(&movie, DemoScene::Aurora, 160, 90, 48);
    make_movie(&namesake, DemoScene::Dunes, 160, 90, 12);
    let (mut s, items, _) = session_with(&[&movie, &namesake]);
    let rate = FrameRate::FPS_24;
    let seq = s.state.active_sequence.unwrap();
    for t in Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().all_tracks_mut() {
        for it in &mut t.items {
            if it.item == items[0] {
                (it.source_in, it.duration) = (rate.tick_of(20), rate.tick_of(12));
            } else {
                it.start = rate.tick_of(12);
            }
        }
    }
    let shown: Vec<_> = [0, 3, 11, 12, 20].map(|f| frame_rgba(&mut s, f, 1.0)).into();
    let path = root.join("p.fcproj");
    s.execute("file.save", json!({"path": path})).unwrap();
    drop(s);
    // in the handles: the trimmed copy would hold it, though the edit doesn't show it
    damage_picture(&movie, 18);
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();

    // cancelled during the whole copy: neither it nor a project is left
    let dest = root.join("Cancelled");
    crate::project_manager::CANCEL_IN.set(Some(crate::project_manager::Copying::WholeInsteadOfTrimmed));
    s.execute("file.projectManager", json!({"destination": dest, "mode": "consolidate", "preset": "h264", "handles": 4, "wait": true})).unwrap();
    crate::project_manager::CANCEL_IN.set(None);
    assert_eq!(s.jobs[0].result.lock().unwrap().clone().unwrap().unwrap_err(), "cancelled");
    let left: Vec<_> = std::fs::read_dir(&dest).unwrap().map(|e| e.unwrap().path()).collect();
    assert!(left.is_empty(), "{left:?}");
    s.jobs.clear();

    let dest = root.join("Archive");
    let r = s.execute("file.projectManager", json!({"destination": dest, "mode": "consolidate", "preset": "h264", "handles": 4, "wait": true})).unwrap();
    let result = job_result(&mut s);
    assert!(result.get("error").is_none(), "{result}");
    assert!(result["warnings"].as_array().is_some_and(|w| w.len() == 1 && w[0].as_str().unwrap().contains("0.75 s")), "{result}");

    let mut t = Session::default();
    t.execute("file.open", json!({"path": r["project"]})).unwrap();
    let copy = media_file(&t, items[0]);
    assert!(Path::new(&copy).starts_with(&dest) && copy.ends_with(".mov"), "{copy}");
    assert!(std::fs::read(&copy).unwrap() == std::fs::read(&movie).unwrap(), "the original's own bytes are archived");
    assert!(media_file(&t, items[1]).ends_with(".mp4"), "the other clip is trimmed all the same");
    let mut written: Vec<_> = std::fs::read_dir(&dest).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e != "fcproj")).collect();
    written.sort();
    let mut used = [copy, media_file(&t, items[1])].map(std::path::PathBuf::from);
    used.sort();
    assert_eq!(written, used, "the incomplete copy is removed");
    for (f, before) in [0, 3, 11].into_iter().zip(&shown) {
        assert!(frame_rgba(&mut t, f, 1.0) == *before, "frame {f} is the one the edit showed");
    }
    drop((s, t));
    let _ = std::fs::remove_dir_all(&root);
}

/// Sound and pictures of half a second of a scene, one of which can't be had in the second half.
struct HalfGone {
    inner: SharedSource,
    sound: bool,
}

const HALF: Tick = Tick(filmcraft_time::TICKS_PER_SECOND / 4);

impl MediaSource for HalfGone {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        if !self.sound && req.time >= HALF { Err(MediaError::Unsupported("test picture".into())) } else { self.inner.video_frame(req) }
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        let end = Tick::from_units(start + frames as i64, i64::from(sample_rate));
        if self.sound && end > HALF { Err(MediaError::Io("test read failed".into())) } else { self.inner.audio(start, frames, sample_rate) }
    }
}

fn half_gone(name: &str, _: Arc<[u8]>) -> Option<filmcraft_media::Result<SharedSource>> {
    let sound = name.ends_with(".halfsound.mov");
    (sound || name.ends_with(".halfpicture.mov")).then(|| {
        let scene = Generator::Demo(DemoScene::Aurora);
        let inner = Arc::new(filmcraft_media::generators::GeneratorSource::new(scene, 64, 36, FrameRate::FPS_24, HALF + HALF));
        Ok(Arc::new(HalfGone { inner, sound }) as SharedSource)
    })
}

/// Import `file` with ingest transcoding on, and the finished job's result.
fn ingested(s: &mut Session, file: &Path, dest: &Path) -> (ItemId, Value) {
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "transcode", "destination": dest, "preset": "prores_lt"})).unwrap();
    let r = s.execute("file.import", json!({"paths": [file]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")));
    (item, job_result(s))
}

/// Sound that can't be read is lost as much as a picture, and so is a picture of an unsupported
/// kind, which reaches the transcode as the "unreadable" slate and not as an error.
#[test]
fn an_ingest_transcode_with_lost_sound_or_a_slate_picture_is_not_used() {
    for (file, why) in [("clip.halfsound.mov", "test read failed"), ("clip.halfpicture.mov", "test picture")] {
        let root = tmp_dir("ingest-half-gone");
        let original = root.join(file);
        std::fs::write(&original, b"half").unwrap();
        let mut s = Session::default();
        s.media.register_opener(half_gone);
        let dest = root.join("Ingested");
        let (item, result) = ingested(&mut s, &original, &dest);
        assert_eq!(Path::new(&media_file(&s, item)), original, "{result}");
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0, "the incomplete copy is removed");
        assert!(result["warnings"][0].as_str().is_some_and(|w| w.contains(why)), "{result}");
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}

fn be32(b: &[u8], at: usize) -> usize {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

fn put32(b: &mut [u8], at: usize, v: usize) {
    b[at..at + 4].copy_from_slice(&u32::try_from(v).unwrap().to_be_bytes());
}

/// Where the boxes of type `path[0]`, in them `path[1]` and so on, start: one list per match.
fn boxes(b: &[u8], range: std::ops::Range<usize>, path: &[&[u8; 4]]) -> Vec<Vec<usize>> {
    let (mut at, mut found) = (range.start, Vec::new());
    while at + 8 <= range.end {
        let size = match be32(b, at) {
            1 => be32(b, at + 12),
            n => n,
        };
        if &b[at + 4..at + 8] == path[0] {
            match &path[1..] {
                [] => found.push(vec![at]),
                rest => found.extend(boxes(b, at + 8..at + size, rest).into_iter().map(|p| [vec![at], p].concat())),
            }
        }
        at += size.max(8);
    }
    found
}

const STBL: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"minf", b"stbl"];

/// The box `kind` of the picture track's sample table, after the boxes that hold it.
fn table(b: &[u8], kind: &[u8; 4]) -> Vec<usize> {
    let path = [&STBL[..], &[kind]].concat();
    let video = boxes(b, 0..b.len(), &[&STBL[..], &[b"stsz"]].concat()).iter().position(|p| be32(b, p[5] + 16) == 12).unwrap();
    boxes(b, 0..b.len(), &path)[video].clone()
}

/// Files that are whole, or as whole as they ever were: each is transcoded and used, with no
/// warning. A reader holds the picture before a gap or past the last one, and gives silence where
/// the sound has ended.
#[test]
fn an_ingest_transcode_of_an_uneven_but_readable_file_is_used() {
    type Change = fn(&mut Vec<u8>);
    let cases: [(&str, Change); 6] = [
        ("whole.mov", |_| {}),
        ("whole.mp4", |_| {}),
        ("no-sound.mov", |b| {
            let at = b.windows(8).position(|w| w == b"mhlrsoun").unwrap();
            b[at + 4..at + 8].copy_from_slice(b"free");
        }),
        // the last picture's bytes are past the end of the file: fewer pictures than listed
        ("cut-short.mov", |b| {
            let at = *table(b, b"stsz").last().unwrap();
            put32(b, at + 20 + 11 * 4, 0x7fff_0000);
        }),
        // the pictures last twice as long as the sound
        ("sound-ends-early.mov", |b| {
            let at = *table(b, b"stts").last().unwrap();
            assert_eq!((be32(b, at + 12), be32(b, at + 16)), (1, 12));
            let delta = be32(b, at + 20);
            put32(b, at + 20, delta * 2);
        }),
        // variable frame rate with a gap: the 6th picture stays for six frames
        ("variable-rate.mov", |b| {
            let path = table(b, b"stts");
            let at = path[5];
            let delta = be32(b, at + 20);
            assert!(boxes(b, 0..b.len(), &[b"mdat"])[0][0] < path[0], "sample offsets stay when moov grows");
            let entries = [5, delta, 1, delta * 6, 6, delta].map(|v| u32::try_from(v).unwrap().to_be_bytes()).concat();
            b.splice(at + 16..at + 24, entries);
            put32(b, at + 12, 3);
            for p in path {
                let size = be32(b, p);
                put32(b, p, size + 16);
            }
        }),
    ];
    for (name, change) in cases {
        let root = tmp_dir("ingest-uneven");
        let original = root.join(name);
        make_movie(&original, DemoScene::Aurora, 160, 90, 12);
        let mut bytes = std::fs::read(&original).unwrap();
        change(&mut bytes);
        std::fs::write(&original, bytes).unwrap();
        let mut s = Session::default();
        let dest = root.join("Ingested");
        let (item, result) = ingested(&mut s, &original, &dest);
        assert!(result["warnings"].as_array().is_none_or(Vec::is_empty), "{name}: {result}");
        assert!(Path::new(&media_file(&s, item)).starts_with(&dest), "{name}: {result}");
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The MP4 reader answers for a sound packet that does not decode with silence, not an error. The
/// first and the last packet are priming and the recording's end: they never count.
#[test]
fn an_ingest_transcode_with_a_silenced_sound_packet_is_not_used() {
    let root = tmp_dir("ingest-silenced");
    let original = root.join("clip.mp4");
    make_movie(&original, DemoScene::Aurora, 160, 90, 24);
    let mut bytes = std::fs::read(&original).unwrap();
    // the sound is the track with other than 24 samples; a later chunk starts with a packet between the first and the last
    let sound = boxes(&bytes, 0..bytes.len(), &[&STBL[..], &[b"stsz"]].concat()).iter().position(|p| be32(&bytes, p[5] + 16) != 24).unwrap();
    let stco = boxes(&bytes, 0..bytes.len(), &[&STBL[..], &[b"stco"]].concat())[sound][5];
    let chunks = be32(&bytes, stco + 12);
    assert!(chunks > 1, "{chunks} chunks of sound");
    let at = be32(&bytes, stco + 16 + chunks / 2 * 4);
    bytes[at..at + 64].fill(0xFF);
    std::fs::write(&original, bytes).unwrap();
    let mut s = Session::default();
    let dest = root.join("Ingested");
    let (item, result) = ingested(&mut s, &original, &dest);
    assert_eq!(Path::new(&media_file(&s, item)), original, "{result}");
    assert!(result["warnings"][0].as_str().is_some_and(|w| w.contains("silenced")), "{result}");
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// What a copy lost is its own word. The item's shared offline record is not: a change of the item
/// while the job runs (made offline, and undone) lets the copy write nothing there.
#[test]
fn a_slate_counts_after_the_item_changed_during_the_job() {
    let root = tmp_dir("loss-generation");
    let original = root.join("clip.halfpicture.mov");
    std::fs::write(&original, b"half").unwrap();
    let mut s = Session::default();
    s.media.register_opener(half_gone);
    let r = s.execute("file.import", json!({"paths": [original]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap());
    // what an ingest transcode reads, and what Consolidate does
    let own = s.media.open_copy(&s.project, item, &*s.services, s.media.last_change()).unwrap().0;
    let shared = s.media.full_res_source(&s.project, item, &*s.services).unwrap();
    let watched = [own, shared].map(crate::transcode_loss::watch);
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();

    for (copy, loss) in &watched {
        copy.video_frame(FrameRequest::full(Tick::ZERO)).unwrap();
        assert_eq!(loss.first(), None);
        copy.video_frame(FrameRequest::full(HALF)).expect("the slate");
        assert!(s.media.offline_status(item).is_none(), "the premise: the shared record says nothing");
        assert!(loss.first().is_some_and(|why| why.contains("test picture")));
    }
    drop((watched, s));
    let _ = std::fs::remove_dir_all(&root);
}

/// `take.MOV` and `take.mov` are one file on Windows and macOS, so a name planned for another file
/// is taken in any case.
#[test]
fn an_output_never_takes_a_name_planned_in_another_case() {
    let root = tmp_dir("reserve-case");
    let planned = root.join("take.mov").to_string_lossy().into_owned();
    let output = crate::proxies::reserve_unique_path(&root, "take", "", "MOV", std::slice::from_ref(&planned)).unwrap();
    assert_eq!(crate::proxies::unique_path(&root, "take", "", "MOV", &[planned]), root.join("take 3.MOV"));
    assert_eq!(output.path(), root.join("take 2.MOV"));
    drop(output);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

/// A copy that can't be removed is named: another program holding it open keeps it on Windows.
#[cfg(windows)]
#[test]
fn a_rejected_copy_that_stays_behind_is_named() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ_WRITE: u32 = 1 | 2;
    let root = tmp_dir("reserve-left");
    let reserve = || crate::proxies::reserve_unique_path(&root, "take", "", "mov", &[]).unwrap();
    let output = reserve();
    let path = output.path().to_path_buf();
    let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ_WRITE).open(&path).unwrap();
    let left = output.discard().expect("the file stays while another handle holds it");
    assert!(left.contains(&*path.to_string_lossy()), "{left}");
    assert!(path.exists());
    drop(held);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(reserve().discard(), None);
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// Copies that stay behind are named when the job is cancelled too, where no report says so.
#[cfg(windows)]
#[test]
fn a_cancelled_consolidate_names_the_copies_that_stay_behind() {
    use crate::project_manager::{CANCEL_IN, Copying, HELD};
    let root = tmp_dir("consolidate-left");
    let movie = root.join("take.mov");
    make_movie(&movie, DemoScene::Aurora, 160, 90, 12);
    damage_picture(&movie, 6);
    // while the trimmed copy is made: that one stays; while the whole one is: both do
    for (copying, stays) in [(Copying::Trimmed, 1), (Copying::WholeInsteadOfTrimmed, 2)] {
        let (mut s, _, _) = session_with(&[&movie]);
        let dest = root.join(format!("{copying:?}"));
        HELD.set(Some(Vec::new()));
        CANCEL_IN.set(Some(copying));
        s.execute("file.projectManager", json!({"destination": dest, "mode": "consolidate", "preset": "h264", "wait": true})).unwrap();
        CANCEL_IN.set(None);
        let held = HELD.take();
        assert_eq!(s.jobs[0].result.lock().unwrap().clone().unwrap().unwrap_err(), "cancelled");
        let warnings = s.jobs[0].progress.warnings.lock().unwrap().clone();
        let mut left: Vec<_> = std::fs::read_dir(&dest).unwrap().map(|e| e.unwrap().path().to_string_lossy().into_owned()).collect();
        left.sort_by_key(|p| p.ends_with(".mov")); // the trimmed copy, then the whole one
        assert_eq!((left.len(), warnings.len()), (stays, stays), "{left:?} {warnings:?}");
        assert!(left.iter().zip(&warnings).all(|(path, said)| said.contains(path)), "{left:?} {warnings:?}");
        s.poll_persistence();
        let logged = s.log.entries.iter().filter(|e| left.iter().any(|path| e.message.contains(path))).count();
        assert_eq!(logged, stays, "the Events panel says so");
        drop((held, s));
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Another program put its own file at the name while the original was copied there: the project
/// must not use that one. Only Unix can tell the two apart.
#[cfg(unix)]
#[test]
fn a_whole_copy_replaced_while_it_is_written_is_an_error() {
    let root = tmp_dir("whole-replaced");
    let from = root.join("original.mov");
    std::fs::write(&from, b"original").unwrap();
    let output = crate::proxies::reserve_unique_path(&root, "take", "", "mov", &[]).unwrap();
    let path = output.path().to_path_buf();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"theirs").unwrap();
    let copied = crate::project_manager::copy_into(&from.to_string_lossy(), &output, &Default::default());
    assert!(copied.unwrap_err().to_string().contains("was replaced"));
    drop(output);
    assert_eq!(std::fs::read(&path).unwrap(), b"theirs", "theirs stays");
    let _ = std::fs::remove_dir_all(&root);
}
