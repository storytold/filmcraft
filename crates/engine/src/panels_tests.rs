//! Tests of the panel commands (`panels`): Events log, Metadata edits with undo.

use filmcraft_project::{ItemId, Label};
use serde_json::{Value, json};

use crate::Session;
use crate::panels::{Level, metadata_fields};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn first_media(s: &Session) -> ItemId {
    s.project.items.values().filter(|i| i.as_media().is_some()).map(|i| i.id).min().expect("a media item")
}

fn field<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("no field {name}: {v}"))
}

#[test]
fn metadata_edits_are_undoable_and_saved_in_the_project() {
    let mut s = demo();
    let id = first_media(&s);
    let name = s.project.item(id).unwrap().name.clone();
    let g = s.execute("metadata.get", json!({"item": id.0})).unwrap();
    assert_eq!(field(&g, "Name")["value"], json!(name));
    assert_eq!(field(&g, "Media Start")["editable"], json!(false));
    assert_eq!(field(&g, "Description")["value"], json!(""));
    for f in ["Frame Rate", "Media End", "Media Duration", "Video Info", "Video Codec", "Color Space", "File Path", "Scene", "Shot", "Log Note", "Tape Name"] {
        field(&g, f);
    }

    let undo0 = s.history.undo.len();
    s.execute("metadata.set", json!({"item": id.0, "field": "Description", "value": "Wide establishing shot"})).unwrap();
    assert_eq!(s.project.item(id).unwrap().metadata["Description"], "Wide establishing shot");
    assert_eq!(s.history.undo.len(), undo0 + 1);
    assert_eq!(s.history.undo.last().unwrap().0, "Edit Metadata");
    // several fields in one step, including the name and the label
    s.execute("metadata.set", json!({"item": id.0, "fields": {"Scene": "12", "Shot": "4B", "Name": "Hero Shot", "Label": "Mango"}})).unwrap();
    assert_eq!(s.history.undo.len(), undo0 + 2);
    let it = s.project.item(id).unwrap();
    assert_eq!((it.name.as_str(), it.label, it.metadata["Scene"].as_str(), it.metadata["Shot"].as_str()), ("Hero Shot", Label::Mango, "12", "4B"));
    // the same value again is not a new undo step
    s.execute("metadata.set", json!({"item": id.0, "field": "Scene", "value": "12"})).unwrap();
    assert_eq!(s.history.undo.len(), undo0 + 2);
    // undo / redo
    s.execute("edit.undo", json!({})).unwrap();
    let it = s.project.item(id).unwrap();
    assert_eq!((it.name.as_str(), it.metadata.get("Scene")), (name.as_str(), None));
    assert_eq!(it.metadata["Description"], "Wide establishing shot");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.item(id).unwrap().name, "Hero Shot");
    // an empty value removes the field
    s.execute("metadata.set", json!({"item": id.0, "field": "Shot", "value": ""})).unwrap();
    assert!(!s.project.item(id).unwrap().metadata.contains_key("Shot"));
    // errors: read-only fields, bad labels, empty names; nothing changes
    let n = s.history.undo.len();
    for bad in [
        json!({"field": "Media Start", "value": "01:00:00:00"}),
        json!({"field": "Label", "value": "Plaid"}),
        json!({"field": "Name", "value": " "}),
        json!({}),
    ] {
        let mut p = bad.clone();
        p["item"] = json!(id.0);
        assert!(s.execute("metadata.set", p).is_err(), "{bad}");
    }
    assert_eq!(s.history.undo.len(), n);
    // saved in the project file and read back
    let bytes = filmcraft_format::encode(&s.project, false);
    let back = filmcraft_format::decode(&bytes).unwrap().project;
    assert_eq!(back.item(id).unwrap().metadata["Scene"], "12");
}

/// The Out Point is the last frame the marks keep, the frame a Source edit places last and the
/// Project panel's Video Out Point. It read one frame earlier.
#[test]
fn metadata_out_point_is_the_last_frame_kept() {
    let mut s = demo();
    let id = s.project.items.values().filter(|i| i.as_media().is_some() && i.has_video()).map(|i| i.id).min().expect("a video clip");
    s.execute("source.open", json!({"item": id.0})).unwrap();
    s.execute("markers.markIn", json!({"target": "source", "frame": 24})).unwrap();
    s.execute("markers.markOut", json!({"target": "source", "frame": 71})).unwrap();
    let g = s.execute("metadata.get", json!({"item": id.0})).unwrap();
    let it = s.project.item(id).unwrap();
    for (field_name, column) in [("In Point", "Video In Point"), ("Out Point", "Video Out Point")] {
        assert_eq!(field(&g, field_name)["value"], json!(crate::project_panel::cell(&s.project, it, column).0), "{field_name}");
    }
    let (_, range) = crate::commands::source_range(&s).unwrap();
    let rate = it.frame_rate();
    assert_eq!((rate.frame_at(range.start), rate.frame_at(range.end())), (24, 72), "a Source edit places frames 24 to 71");
}

#[test]
fn metadata_targets_follow_the_selection() {
    let mut s = demo();
    let seq = s.active_sequence().unwrap().clone();
    let clip = &seq.video_tracks[0].items[0];
    // nothing selected in the Project panel: the timeline selection
    s.state.project_selection.clear();
    s.state.selection = vec![clip.id];
    let g = s.execute("metadata.get", json!({})).unwrap();
    assert_eq!(g["item"], json!(clip.item.0));
    // a timeline clip by id
    let g = s.execute("metadata.get", json!({"clip": clip.id.0})).unwrap();
    assert_eq!(g["item"], json!(clip.item.0));
    s.execute("metadata.set", json!({"clip": clip.id.0, "field": "Log Note", "value": "soft focus"})).unwrap();
    assert_eq!(s.project.item(clip.item).unwrap().metadata["Log Note"], "soft focus");
    // the Project panel selection wins
    let other = first_media(&s);
    s.state.project_selection = vec![other];
    assert_eq!(s.execute("metadata.get", json!({})).unwrap()["item"], json!(other.0));
    s.state.project_selection.clear();
    s.state.selection.clear();
    assert!(s.execute("metadata.get", json!({})).is_err());
}

/// A loaded project can hold a subclip of a subclip (Make Subclip itself always subclips the
/// media). It shows what a subclip of that media over the same range shows: the media's streams,
/// and its timecodes at the media's rate.
#[test]
fn a_subclip_of_a_subclip_shows_the_media_fields_of_a_subclip_of_its_media() {
    // a subclip that starts after the media does, so its Media Start shows the rate it is read at
    let (s, _, direct, nested) = crate::media_test_util::subclip_chain(10, 40);
    let fields = |id| metadata_fields(&s.project, id, String::from).into_iter().filter(|f| f.name != "Name").collect::<Vec<_>>();
    assert!(fields(direct).iter().any(|f| f.name == "Video Info"), "a subclip of the media shows its streams");
    assert_eq!(fields(nested), fields(direct));
}

#[test]
fn events_log_failed_commands_jobs_and_messages() {
    let mut s = demo();
    s.execute("events.clear", json!({})).unwrap();
    assert!(s.execute("clip.rename", json!({})).is_err());
    assert!(s.execute("clip.rename", json!({})).is_err());
    let l = s.execute("events.list", json!({})).unwrap();
    let e = &l["entries"].as_array().unwrap()[0];
    assert_eq!((e["level"].as_str(), e["source"].as_str(), e["count"].as_u64()), (Some("error"), Some("clip.rename"), Some(2)));
    assert!(e["message"].as_str().unwrap().contains("name"), "{e}");
    // a disabled command is a warning
    s.history.undo.clear();
    assert!(s.execute("edit.undo", json!({})).is_err());
    assert_eq!(s.log.entries.back().map(|e| (e.level, e.source.as_str())), Some((Level::Warning, "edit.undo")));
    // messages are info
    s.toast("Saved");
    s.error_toast("autosave", "disk full");
    let l = s.execute("events.list", json!({"level": "error"})).unwrap();
    assert!(l["entries"].as_array().unwrap().iter().all(|e| e["level"] == "error"));
    assert_eq!(l["counts"]["error"], json!(2));
    assert_eq!(l["counts"]["info"], json!(1));
    let last = l["entries"].as_array().unwrap().last().unwrap()["id"].as_u64().unwrap();
    assert!(s.execute("events.list", json!({"since": last})).unwrap()["entries"].as_array().unwrap().is_empty());
    // nested commands report only the outer failure; queries and successes add nothing
    let before = s.log.entries.len();
    s.execute("project.inspect", json!({})).unwrap();
    assert_eq!(s.log.entries.len(), before);
    s.execute("events.clear", json!({})).unwrap();
    assert!(s.log.entries.is_empty());
}

#[test]
fn events_report_background_jobs() {
    let mut s = demo();
    s.execute("events.clear", json!({})).unwrap();
    let job = |id, label: &str| crate::Job::new(id, label.into(), crate::JobKind::Other);
    let (a, b, c) = (job(901, "Export a.mp4"), job(902, "Create Proxies"), job(903, "Scene Edit Detection"));
    s.jobs.extend([a.clone(), b.clone(), c.clone()]);
    s.poll_persistence();
    assert_eq!(s.log.entries.iter().filter(|e| e.message.starts_with("Started:")).count(), 3);
    *a.result.lock().unwrap() =
        Some(Ok(filmcraft_export::Report { path: "a.mp4".into(), frames: 1, seconds: 0.1, bytes: 1, render_fps: 10.0, ..Default::default() }));
    *b.result.lock().unwrap() = Some(Err("disk full".into()));
    c.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    *c.result.lock().unwrap() = Some(Err("cancelled".into()));
    let l = s.execute("events.list", json!({})).unwrap();
    let msgs: Vec<(String, String)> =
        l["entries"].as_array().unwrap().iter().map(|e| (e["level"].as_str().unwrap().into(), e["message"].as_str().unwrap().into())).collect();
    assert!(msgs.contains(&("info".into(), "Finished: Export a.mp4".into())), "{msgs:?}");
    assert!(msgs.contains(&("error".into(), "Failed: Create Proxies: disk full".into())), "{msgs:?}");
    assert!(msgs.contains(&("warning".into(), "Cancelled: Scene Edit Detection".into())), "{msgs:?}");
    // reported once
    s.poll_persistence();
    assert_eq!(s.log.entries.len(), 6);
}

/// #3952: a finished export's warnings (hardware encoding asked for, but the software encoder ran)
/// show in Events after its "Finished" line, once each, so the desktop app says so too.
#[test]
fn events_show_a_finished_exports_warnings() {
    let fell_back = "hardware encoding declined (NVENC: two-pass VBR); the software H.264 encoder ran";
    let other = "another thing the export reported";
    for (name, warnings) in [("none", vec![]), ("fallback", vec![fell_back]), ("two", vec![fell_back, other])] {
        let mut s = demo();
        s.execute("events.clear", json!({})).unwrap();
        let job = crate::Job::new(911, "Export a.mp4".into(), crate::JobKind::Export);
        s.jobs.push(job.clone());
        let warnings: Vec<String> = warnings.into_iter().map(String::from).collect();
        let report = filmcraft_export::Report { path: "a.mp4".into(), encoder: Some("software".into()), warnings: warnings.clone(), ..Default::default() };
        *job.result.lock().unwrap() = Some(Ok(report));
        let l = s.execute("events.list", json!({})).unwrap();
        let msgs: Vec<(String, String)> = l["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["level"].as_str().unwrap().into(), e["message"].as_str().unwrap().into()))
            .filter(|(_, m): &(String, String)| m.contains("Export a.mp4"))
            .collect();
        let mut want = vec![("info".to_string(), "Started: Export a.mp4".to_string()), ("info".into(), "Finished: Export a.mp4".into())];
        want.extend(warnings.iter().map(|w| ("warning".to_string(), format!("Export a.mp4: {w}"))));
        assert_eq!(msgs, want, "{name}");
        // reported once
        let n = s.log.entries.len();
        s.poll_persistence();
        assert_eq!(s.log.entries.len(), n, "{name}");
    }
}

/// A message names three files, each short enough to leave room for the others, and counts the rest.
#[test]
fn a_message_shortens_long_names_and_counts_the_rest() {
    let mut s = Session::default();
    let media = |name: String, status| crate::media_pool::OfflineMedia { item: 1, name, path: String::new(), status, error: String::new() };
    let long = format!("{}.mov", "가".repeat(200));
    let list = vec![media(long, "missing"), media("b.mov".into(), "unreadable"), media("c.mov".into(), "missing"), media("d.mov".into(), "missing")];
    s.export_offline.insert(7, std::sync::Arc::new(std::sync::Mutex::new(list)));
    let text = crate::panels::unavailable_media(&s, [7]).unwrap();
    assert!(text.ends_with(".mov (missing), b.mov (unreadable), c.mov (missing) and 1 more"), "{text}");
    assert!(text.chars().count() < 120, "{text}");
    assert_eq!(crate::panels::unavailable_media(&s, [8]), None);
}

/// The queue's last message names the media its exports went without: the message of the one that
/// missed it is gone by then. The last export's own message does not take its place, and why that
/// one failed still shows. A queue that used all its media ends as before. Quick Export says it as
/// Export does.
#[test]
fn a_queue_and_a_quick_export_say_which_media_they_went_without() {
    let dir = crate::media_test_util::tmp_dir("queue-messages");
    let gone = dir.join("gone.wav");
    crate::media_test_util::write_wav(&gone, 0.25);
    let mut s = Session::default();
    let sequence = |s: &mut Session, item: Option<u64>| {
        let seq = s.execute("file.newSequence", json!({"width": 64, "height": 48, "fps": 24})).unwrap()["item"].as_u64();
        let item = item.unwrap_or_else(|| s.execute("file.newColorMatte", json!({"color": "#ff6600", "seconds": 0.25})).unwrap()["item"].as_u64().unwrap());
        s.execute("timeline.place", json!({"item": item, "time": 0})).unwrap();
        seq
    };
    sequence(&mut s, None);
    let good = s.state.active_sequence.unwrap();
    let tone = s.execute("file.import", json!({"paths": [gone.to_string_lossy()]})).unwrap()["items"][0].as_u64();
    sequence(&mut s, tone);
    let bad = s.state.active_sequence.unwrap();
    let saved = dir.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    std::fs::remove_file(&gone).unwrap();
    // the messages of a queue of `order`; None can't write its file: its folder is a file
    let run = |order: &[Option<filmcraft_project::ItemId>]| -> Vec<(String, bool)> {
        let mut s = Session::default();
        s.execute("file.open", json!({"path": saved})).unwrap();
        for (i, seq) in order.iter().enumerate() {
            s.state.active_sequence = Some(seq.unwrap_or(good));
            let folder = if seq.is_some() { dir.clone() } else { dir.join("p.fcproj") };
            s.execute("export.queue.add", json!({"format": "wav", "path": folder.join(format!("{}-{i}.wav", order.len())).to_string_lossy()})).unwrap();
        }
        s.drain_events();
        s.execute("export.queue.start", json!({})).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while s.export_queue.is_active() && std::time::Instant::now() < until {
            s.poll_persistence();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        s.poll_persistence();
        s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, error } = e { Some((message, error)) } else { None }).collect()
    };
    let (good, bad) = (Some(good), Some(bad));
    assert_eq!(run(&[good, good]), [("Export queue finished".to_string(), false)]);
    let end = ("Export queue finished, without some media: gone.wav (missing)".to_string(), true);
    for order in [[bad, good], [good, bad], [bad, bad]] {
        let toasts = run(&order);
        assert_eq!(toasts.last(), Some(&end), "{toasts:?}");
        let own = toasts.iter().filter(|(m, error)| *error && m.starts_with("Queue: ") && m.ends_with("gone.wav (missing)")).count();
        assert_eq!(own, order.iter().filter(|seq| **seq == bad).count(), "{toasts:?}");
    }
    // the reason of a last export that failed is in the message the window ends on, either way
    let toasts = run(&[good, None]);
    assert!(toasts.contains(&("Export queue finished (1 failed)".into(), true)), "{toasts:?}");
    assert!(matches!(toasts.last(), Some((m, true)) if m.contains("2-1.wav failed: I/O")), "{toasts:?}");
    let toasts = run(&[bad, None]);
    let start = "Export queue finished (1 failed), without some media: gone.wav (missing); Queue: Sequence 01 → 2-1.wav failed: I/O";
    assert!(matches!(toasts.last(), Some((m, true)) if m.starts_with(start)), "{toasts:?}");

    let mut s = Session::default();
    s.execute("file.open", json!({"path": saved})).unwrap();
    s.state.active_sequence = bad;
    s.drain_events();
    let r = s.execute("export.quick", json!({"path": dir.join("quick.wav").to_string_lossy(), "preset": "Waveform Audio 48 kHz 16-bit"})).unwrap();
    let job = s.jobs.iter().find(|j| r["job"] == j.id).unwrap().clone();
    assert_eq!(job.kind, crate::JobKind::QuickExport);
    while job.result.lock().unwrap().is_none() {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    s.poll_persistence();
    let toasts: Vec<_> = s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }).collect();
    assert!(matches!(&toasts[..], [m] if m.starts_with("Quick Export ") && m.ends_with("gone.wav (missing)")), "{toasts:?} {:?}", job.result.lock().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session for the export queue in its own folder: a complete sequence, one whose only clip is a
/// sound file that is gone, and a long one with that clip.
struct QueueRuns {
    dir: std::path::PathBuf,
    good: filmcraft_project::ItemId,
    bad: filmcraft_project::ItemId,
    long: filmcraft_project::ItemId,
    added: usize,
}

impl QueueRuns {
    fn new(name: &str) -> (Self, Session) {
        let dir = crate::media_test_util::tmp_dir(name);
        let gone = dir.join("gone.wav");
        crate::media_test_util::write_wav(&gone, 0.25);
        let mut s = Session::default();
        let tone = s.execute("file.import", json!({"paths": [gone.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
        let mut matte = |seconds: f64| s.execute("file.newColorMatte", json!({"color": "#ff6600", "seconds": seconds})).unwrap()["item"].as_u64().unwrap();
        let (short, hour) = (matte(0.25), matte(3600.0));
        let mut sequence = |items: &[u64]| {
            s.execute("file.newSequence", json!({"width": 64, "height": 48, "fps": 24})).unwrap();
            for item in items {
                s.execute("timeline.place", json!({"item": item, "time": 0})).unwrap();
            }
            s.state.active_sequence.unwrap()
        };
        let (good, bad, long) = (sequence(&[short]), sequence(&[tone]), sequence(&[hour, tone]));
        let saved = dir.join("p.fcproj");
        s.execute("file.saveAs", json!({"path": saved.to_string_lossy()})).unwrap();
        std::fs::remove_file(&gone).unwrap();
        let mut s = Session::default();
        s.execute("file.open", json!({"path": saved.to_string_lossy()})).unwrap();
        (Self { dir, good, bad, long, added: 0 }, s)
    }

    /// Queues `seq`; not `writable`: its folder is a file, so its export fails.
    fn add(&mut self, s: &mut Session, seq: filmcraft_project::ItemId, writable: bool) -> u64 {
        self.added += 1;
        s.state.active_sequence = Some(seq);
        let folder = if writable { self.dir.clone() } else { self.dir.join("p.fcproj") };
        let path = folder.join(format!("{}.wav", self.added));
        s.execute("export.queue.add", json!({"format": "wav", "path": path.to_string_lossy()})).unwrap()["added"][0].as_u64().unwrap()
    }

    /// Queues an export that is refused as it starts, so it gets no job.
    fn add_refused(&mut self, s: &mut Session) {
        self.add(s, self.good, true);
        s.export_queue.items.last_mut().unwrap().settings.caption_sidecar_every_frame = true;
    }
}

/// Polls until no export runs or waits, `each` after every poll, and gives the last message.
fn last_queue_message(s: &mut Session, mut each: impl FnMut(&mut Session)) -> Option<String> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.export_queue.is_active() && std::time::Instant::now() < until {
        s.poll_persistence();
        each(s);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    s.poll_persistence();
    s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }).next_back()
}

/// A cancelled export leaves no file, so the queue's last message does not name what it missed.
#[test]
fn the_queues_last_message_leaves_out_a_cancelled_export() {
    let (mut q, mut s) = QueueRuns::new("queue-cancelled");
    let cancelled = q.add(&mut s, q.long, true);
    q.add(&mut s, q.good, true);
    s.execute("export.queue.start", json!({})).unwrap();
    let job = s.export_queue.items[0].job.unwrap();
    let mut asked = false;
    let message = last_queue_message(&mut s, |s| {
        // once it has come to its media, which is at the start
        if !asked && s.jobs.iter().any(|j| j.id == job && j.progress.fraction() > 0.0) {
            s.execute("export.queue.cancel", json!({"id": cancelled})).unwrap();
            asked = true;
        }
    });
    assert_eq!(s.export_queue.items[0].status, crate::export_tools::QueueStatus::Cancelled);
    assert_eq!(s.export_offline[&job].lock().unwrap().len(), 1, "it was cancelled before it read its media: this proves nothing");
    assert_eq!(message.as_deref(), Some("Export queue finished"));
    let _ = std::fs::remove_dir_all(&q.dir);
}

/// Cancelling the queue ends its run at once: an export added while the last one still stops is
/// not said to have gone without the media an earlier one missed.
#[test]
fn a_cancelled_queue_is_not_part_of_the_next_run() {
    let (mut q, mut s) = QueueRuns::new("queue-cancelled-run");
    q.add(&mut s, q.bad, true);
    q.add(&mut s, q.long, true);
    s.execute("export.queue.start", json!({})).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.export_queue.items[1].status != crate::export_tools::QueueStatus::Encoding && std::time::Instant::now() < until {
        s.poll_persistence();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    s.execute("export.queue.cancel", json!({})).unwrap();
    // nothing polled since, so the queue has not seen it stop
    assert_eq!(s.export_queue.items[1].status, crate::export_tools::QueueStatus::Encoding);
    q.add(&mut s, q.good, true);
    s.execute("export.queue.start", json!({})).unwrap();
    assert_eq!(last_queue_message(&mut s, |_| ()).as_deref(), Some("Export queue finished"));
    let _ = std::fs::remove_dir_all(&q.dir);
}

/// The window shows the last message that comes, so the queue's also gives what another export
/// that ended at the same time had to say.
#[test]
fn the_queues_last_message_keeps_that_of_another_export() {
    let (mut q, mut s) = QueueRuns::new("queue-and-export");
    q.add(&mut s, q.bad, true);
    s.execute("export.queue.start", json!({})).unwrap();
    let queued = s.export_queue.items[0].job.unwrap();
    while !s.jobs.iter().any(|j| j.id == queued && j.result.lock().unwrap().is_some()) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let other = crate::Job::new(901, "Export one".into(), crate::JobKind::Export);
    *other.result.lock().unwrap() = Some(Err("disk full".into()));
    s.jobs.push(other);
    let message = last_queue_message(&mut s, |_| ());
    assert_eq!(message.as_deref(), Some("Export queue finished, without some media: gone.wav (missing); Export one failed: disk full"));
    let _ = std::fs::remove_dir_all(&q.dir);
}

/// An export that could not start has no job, and so no message of its own: the queue's last
/// message says why, also of a run in one go that ends with it.
#[test]
fn the_queues_last_message_says_why_an_export_could_not_start() {
    let (mut q, mut s) = QueueRuns::new("queue-refused");
    for wait in [false, true] {
        q.add(&mut s, q.good, true);
        q.add_refused(&mut s);
        s.execute("export.queue.start", json!({"wait": wait})).unwrap();
        let message = last_queue_message(&mut s, |_| ()).unwrap_or_default();
        assert!(message.starts_with("Export queue finished (1 failed); Queue: "), "wait {wait}: {message}");
        assert!(message.contains(" failed: ") && message.contains("captionSidecarEveryFrame"), "wait {wait}: {message}");
    }
    let _ = std::fs::remove_dir_all(&q.dir);
}

/// An export whose thread the system refuses does have a job, which has failed: the reason is said once.
#[test]
fn the_queues_last_message_says_once_why_a_thread_could_not_start() {
    let (mut q, mut s) = QueueRuns::new("queue-no-thread");
    q.add(&mut s, q.good, true);
    crate::export_tools::REFUSE_NEXT_SPAWN.set(true);
    s.execute("export.queue.start", json!({})).unwrap();
    let message = last_queue_message(&mut s, |_| ()).unwrap_or_default();
    assert!(message.starts_with("Export queue finished (1 failed); Queue: "), "{message}");
    assert_eq!(message.matches("could not start the job").count(), 1, "{message}");
    let _ = std::fs::remove_dir_all(&q.dir);
}

/// The queue's last message is about the run that ended: not about the items of earlier runs that
/// are still listed, but about those cleared while it ran, and an item tried again counts once.
#[test]
fn the_queues_last_message_is_about_its_own_run() {
    let (mut q, mut s) = QueueRuns::new("queue-runs");
    let (good, bad) = (q.good, q.bad);
    let mut add = |s: &mut Session, seq, writable: bool| q.add(s, seq, writable);
    let start = |s: &mut Session| s.execute("export.queue.start", json!({})).unwrap();
    let (plain, without) = (Some("Export queue finished"), Some("Export queue finished, without some media: gone.wav (missing)"));

    // the items of the first run stay listed
    add(&mut s, bad, true);
    start(&mut s);
    assert_eq!(last_queue_message(&mut s, |_| ()).as_deref(), without);
    add(&mut s, good, true);
    start(&mut s);
    assert_eq!(last_queue_message(&mut s, |_| ()).as_deref(), plain);
    assert_eq!(s.export_queue.items.len(), 2);

    // cleared as soon as it is done, with the next one running
    add(&mut s, bad, true);
    add(&mut s, good, true);
    start(&mut s);
    let mut cleared = false;
    let message = last_queue_message(&mut s, |s| {
        if !cleared && s.export_queue.items[2].status == crate::export_tools::QueueStatus::Done {
            s.execute("export.queue.clear", json!({})).unwrap();
            cleared = true;
        }
    });
    assert!(cleared && s.export_queue.items.len() == 1, "{:?}", s.export_queue.items.len());
    assert_eq!(message.as_deref(), without);

    // stopped at its last item, a run is over; stopped before, Start goes on with it
    add(&mut s, bad, true);
    start(&mut s);
    s.execute("export.queue.stop", json!({})).unwrap();
    last_queue_message(&mut s, |_| ());
    add(&mut s, good, true);
    start(&mut s);
    assert_eq!(last_queue_message(&mut s, |_| ()).as_deref(), plain);
    add(&mut s, bad, true);
    add(&mut s, good, true);
    start(&mut s);
    s.execute("export.queue.stop", json!({})).unwrap();
    last_queue_message(&mut s, |_| ());
    start(&mut s);
    assert_eq!(last_queue_message(&mut s, |_| ()).as_deref(), without);

    // tried again while the queue runs, it fails twice and counts once
    let failing = add(&mut s, good, false);
    add(&mut s, good, true);
    start(&mut s);
    let (mut again, mut messages) = (false, Vec::new());
    last_queue_message(&mut s, |s| {
        if !again && s.export_queue.items.iter().any(|i| i.id == failing && i.status == crate::export_tools::QueueStatus::Failed) {
            s.execute("export.queue.retry", json!({"id": failing})).unwrap();
            again = true;
        }
        messages.extend(s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }));
    });
    assert!(again && messages.iter().any(|m| m == "Export queue finished (1 failed)"), "{messages:?}");

    // run in one go, the message gives the first three reasons
    add(&mut s, bad, true);
    for _ in 0..5 {
        add(&mut s, good, false);
    }
    s.execute("export.queue.start", json!({"wait": true})).unwrap();
    let message = last_queue_message(&mut s, |_| ()).unwrap();
    assert!(message.starts_with("Export queue finished (5 failed), without some media: gone.wav (missing); Queue: "), "{message}");
    assert_eq!(message.matches(" failed: I/O").count(), 3, "{message}");
    assert!(message.ends_with("; and 2 more failed"), "{message}");
    let _ = std::fs::remove_dir_all(&q.dir);
}

/// A background export that failed, or finished with a clip's file missing, says so in a message:
/// its progress bar goes away in both cases, as it does for an export that worked.
#[test]
fn an_export_that_failed_or_missed_media_shows_a_message() {
    let dir = crate::media_test_util::tmp_dir("export-messages");
    let gone = dir.join("gone.wav");
    crate::media_test_util::write_wav(&gone, 1.0);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 64, "height": 48, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#ff6600", "seconds": 0.25})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V1"})).unwrap();
    // the messages an export to `path` leaves, once however often the jobs are polled
    let messages = |s: &mut Session, path: &std::path::Path, cancel: bool| -> Vec<String> {
        s.drain_events();
        let r = s.execute("file.exportMedia", json!({"path": path.to_string_lossy(), "format": "wav"})).unwrap();
        let job = s.jobs.iter().find(|j| r["job"] == j.id).unwrap().clone();
        if cancel {
            job.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        while job.result.lock().unwrap().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        s.poll_persistence();
        s.poll_persistence();
        s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, error: true } = e { Some(message) } else { None }).collect()
    };
    assert_eq!(messages(&mut s, &dir.join("good.wav"), false), Vec::<String>::new());
    // its folder can't be made: a file has that name
    let failed = messages(&mut s, &dir.join("good.wav").join("a.wav"), false);
    assert!(matches!(&failed[..], [m] if m.starts_with("Export ") && m.contains(" failed: I/O")), "{failed:?}");
    assert_eq!(messages(&mut s, &dir.join("cancelled.wav"), true), Vec::<String>::new());
    // two that fail between two polls share one message: a window shows only the last
    for (id, name) in [(901, "one"), (902, "two")] {
        let job = crate::Job::new(id, format!("Export {name}"), crate::JobKind::Export);
        *job.result.lock().unwrap() = Some(Err("disk full".into()));
        s.jobs.push(job);
    }
    s.poll_persistence();
    let toasts: Vec<_> = s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }).collect();
    assert_eq!(toasts, ["Export one failed: disk full; Export two failed: disk full"]);
    let tone = s.execute("file.import", json!({"paths": [gone.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": tone, "audioTrack": "A1", "time": 0})).unwrap();
    // gone since the project was last open: the session reads no kept copy of it
    let saved = dir.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    std::fs::remove_file(&gone).unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": saved})).unwrap();
    assert_eq!(messages(&mut s, &dir.join("missing.wav"), false), ["Export missing.wav finished without some of its media: gone.wav (missing)"]);
    // the same of an export the host advances step by step, as the browser does
    let (project, seq) = (s.project.clone(), s.state.active_sequence.unwrap());
    let settings = filmcraft_export::ExportSettings {
        format: filmcraft_export::Format::Mjpeg,
        path: dir.join("stepped.mov").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let job = crate::Job::new(990, "Export stepped.mov".into(), crate::JobKind::Export);
    let provider = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources().recording();
    let exporter = filmcraft_export::Exporter::new(project, seq, &settings, &job.progress).unwrap();
    s.export_offline.entry(990).or_default();
    s.stepped.push(crate::SteppedJob { job: 990, exporter, provider, progress: job.progress.clone(), result: job.result.clone() });
    s.jobs.push(job);
    while s.pump_jobs(std::time::Duration::from_millis(1)) {}
    s.drain_events();
    s.poll_persistence();
    let toasts: Vec<_> = s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }).collect();
    assert_eq!(toasts, ["Export stepped.mov finished without some of its media: gone.wav (missing)"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #620: project notes are saved in the project file; typing (one `merge` key) is one undo step.
#[test]
fn project_notes_are_saved_and_typing_is_one_undo_step() {
    let mut s = demo();
    assert_eq!(s.execute("project.notes", json!({})).unwrap()["text"], "");
    let undo0 = s.history.undo.len();
    for text in ["T", "To", "To do: fix the logo at 00:01:02:03"] {
        s.execute("project.setNotes", json!({"text": text, "merge": "1"})).unwrap();
    }
    assert_eq!(s.history.undo.len(), undo0 + 1, "one typing session, one undo step");
    assert_eq!(s.history.undo.last().unwrap().0, "Edit Project Notes");
    // the same text again changes nothing and adds no step
    let r = s.execute("project.setNotes", json!({"text": "To do: fix the logo at 00:01:02:03"})).unwrap();
    assert_eq!(r["changed"], json!(false));
    assert_eq!(s.history.undo.len(), undo0 + 1);

    let loaded = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
    assert_eq!(loaded.project.notes, "To do: fix the logo at 00:01:02:03");
    // an older file without notes still loads, with none
    let mut doc: Value = serde_json::from_slice(&filmcraft_format::encode(&filmcraft_project::Project::new("old"), false)).unwrap();
    doc["schema_version"] = json!(14);
    assert_eq!(filmcraft_format::decode(&serde_json::to_vec(&doc).unwrap()).unwrap().project.notes, "");

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.notes, "");
}

#[test]
fn project_notes_refuse_bad_input() {
    let mut s = demo();
    assert!(s.execute("project.setNotes", json!({})).is_err());
    assert!(s.execute("project.setNotes", json!({"text": 5})).is_err());
    let huge = "x".repeat(crate::panels::MAX_NOTES_BYTES + 1);
    assert!(s.execute("project.setNotes", json!({"text": huge})).is_err());
    assert_eq!(s.project.notes, "");
}

#[test]
fn batch_log_fields_validate_before_edit_and_survive_reopen() {
    let mut s = demo();
    let ids: Vec<_> = s.project.items.values().filter(|it| it.as_media().is_some()).take(2).map(|it| it.id.0).collect();
    let (a, b) = (ids[0], ids[1]);
    for (i, id) in ids.iter().enumerate() {
        s.execute("metadata.set", json!({"item":id,"fields":{"Take":i.to_string(),"Scene":format!("old{i}")}})).unwrap();
    }
    let undo = s.history.undo.len();
    for p in [
        json!({"items":[a,u64::MAX],"fields":{"Scene":"42"}}),
        json!({"items":[a,b],"fields":{"Scene":"42","Frame Rate":"24"}}),
        json!({"items":[a,b],"fields":{"Take":null}}),
        json!({"items":[],"fields":{"Scene":"42"}}),
    ] {
        assert!(s.execute("clip.editMetadata", p).is_err());
    }
    assert_eq!(s.history.undo.len(), undo);
    let p = json!({"items":[a,b,a],"fields":{"Scene":"42A"}});
    assert_eq!(s.execute("clip.editMetadata", p.clone()).unwrap()["changed"], 2);
    assert_eq!(s.execute("clip.editMetadata", p).unwrap()["changed"], 0);
    assert_eq!(s.history.undo.len(), undo + 1);
    s.execute("edit.undo", json!({})).unwrap();
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(s.project.item(ItemId(*id)).unwrap().metadata["Scene"], format!("old{i}"));
    }
    s.execute("edit.redo", json!({})).unwrap();
    let dir = crate::media_test_util::tmp_dir("batch-log");
    let path = dir.join("logged.fcproj");
    s.execute("file.saveAs", json!({"path":path})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path":path})).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let log = &reopened.project.item(ItemId(*id)).unwrap().metadata;
        assert_eq!(log["Scene"], "42A");
        assert_eq!(log["Take"], i.to_string());
    }
    let _ = std::fs::remove_dir_all(dir);
}
