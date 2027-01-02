//! Offer a single numbered still dropped from the OS as either a picture or a sequence.
//! Keep the destination until the choice is made, before importing or placing any media.

use std::sync::Arc;

use craft::ui::dialog::{DialogResult, PromptChoice, StandardPrompt};
use filmcraft_media::sequence::Numbered;
use filmcraft_project::{BinId, ItemId, TrackId};

use super::{FilmcraftApp, Spot, place_imported, sequence_from};
use crate::panels::dialogs;

#[derive(Clone)]
pub(crate) enum Destination {
    Bin,
    EmptyTimeline,
    Append(ItemId),
    Timeline(Spot),
}

#[derive(Clone)]
struct DropRequest {
    project: Arc<()>,
    sequence: Option<ItemId>,
    bin: BinId,
    destination: Destination,
    paths: Vec<String>,
    auto: bool,
    frame: Option<Numbered>,
    scan: Option<Arc<std::sync::OnceLock<Option<String>>>>,
    dialog: Option<egui::Id>,
}

impl DropRequest {
    fn valid(&self, app: &FilmcraftApp) -> bool {
        if !Arc::ptr_eq(&self.project, &app.session.project_instance)
            || app.session.project.root.find_bin(self.bin).is_none()
            || app.session.prefs.media.import_image_sequences != self.auto
        {
            return false;
        }
        match &self.destination {
            Destination::Bin => true,
            Destination::EmptyTimeline => app.session.active_sequence().is_none(),
            Destination::Append(id) => app.session.state.active_sequence == Some(*id) && app.session.active_sequence().is_some(),
            Destination::Timeline(spot) => {
                self.sequence == app.session.state.active_sequence
                    && app.session.active_sequence().is_some_and(|seq| spot.track.is_none_or(|id| seq.track(TrackId(id.0)).is_some()))
            }
        }
    }

    fn report_invalid(app: &mut FilmcraftApp) {
        app.ui.status = tl!("The drop destination or import settings changed. Drop the file again.").into();
    }

    fn apply(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, sequence: bool) {
        if !self.valid(app) {
            Self::report_invalid(app);
            return;
        }
        let items = app.import_paths_as(ctx, std::mem::take(&mut self.paths), sequence, self.bin);
        match &self.destination {
            Destination::Bin => {}
            Destination::EmptyTimeline => sequence_from(app, &items),
            Destination::Append(_) => super::append_items(app, &items),
            Destination::Timeline(spot) => place_imported(app, ctx, spot, &items),
        }
    }
}

/// The largest step between two frame numbers of one run: as far as the importer
/// looks for the next frame on a host that cannot list a folder.
const MAX_STEP: u64 = 100;

/// A drop can be the middle or last frame: give the first file of the run it
/// belongs to, or `None` when no matching frame is near it. Use the importer's
/// numbering rules, including a width change from 9 to 10. Bound directory
/// work, without decoding any pictures.
fn first_frame(path: &str, frame: &Numbered) -> Option<String> {
    let file = std::path::Path::new(path);
    if !file.is_file() {
        return None;
    }
    let name = file.file_name()?.to_str()?;
    let parent = file.parent()?;
    let mut earlier = Vec::new();
    let mut later = false;
    let entries = std::fs::read_dir(if parent.as_os_str().is_empty() { std::path::Path::new(".") } else { parent }).ok()?;
    for entry in entries.take(100_000).flatten() {
        let sibling = entry.file_name();
        let Some(sibling) = sibling.to_str() else { continue };
        let Some(other) = Numbered::parse(sibling) else { continue };
        if other.number == frame.number || other.number.abs_diff(frame.number) > 1_000_000 {
            continue;
        }
        let matches = if other.number < frame.number { other.number_of(name).is_some() } else { frame.number_of(sibling).is_some() };
        // follows links, as the importer does
        if !matches || !entry.path().is_file() {
            continue;
        }
        if other.number < frame.number {
            earlier.push((other.number, sibling.to_owned()));
        } else {
            later |= other.number - frame.number <= MAX_STEP;
        }
    }
    // walk back from the dropped frame: another run, further off, is not this one
    earlier.sort_by_key(|&(number, _)| std::cmp::Reverse(number));
    let mut first = frame.number;
    let mut start = None;
    for (number, sibling) in earlier {
        if first - number > MAX_STEP {
            break;
        }
        if number < first {
            first = number;
            start = Some(format!("{}{sibling}", frame.dir));
        }
    }
    start.or_else(|| later.then(|| path.to_owned()))
}

type Queue = std::collections::VecDeque<DropRequest>;

fn queue_id() -> egui::Id {
    egui::Id::unique("filmcraft.numberedDrops")
}

/// Reserve the drop's place before its scan starts. Even an ordinary drop must
/// wait behind an earlier scan or prompt, or it can be overwritten out of order.
pub(crate) fn defer(app: &mut FilmcraftApp, ctx: &egui::Context, paths: &[String], destination: Destination) -> bool {
    if cfg!(target_arch = "wasm32") || paths.is_empty() {
        return false;
    }
    let auto = app.session.prefs.media.import_image_sequences;
    let frame = match paths {
        [path] if !auto => Numbered::parse(path),
        _ => None,
    };
    let mut queue = ctx.data_mut(|data| data.remove_temp::<Queue>(queue_id())).unwrap_or_default();
    if frame.is_none() && queue.is_empty() {
        return false;
    }
    app.ui.project_panel.sync_project(&app.session.project_instance);
    queue.push_back(DropRequest {
        project: app.session.project_instance.clone(),
        sequence: app.session.state.active_sequence,
        bin: app.import_bin(),
        destination,
        paths: paths.to_vec(),
        auto,
        frame,
        scan: None,
        dialog: None,
    });
    ctx.data_mut(|data| data.insert_temp(queue_id(), queue));
    ctx.request_repaint();
    true
}

impl DropRequest {
    /// Only the oldest request scans, keeping at most one worker alive.
    fn start_scan(&mut self, ctx: &egui::Context) {
        let (Some(frame), Some(path)) = (self.frame.take(), self.paths.first()) else { return };
        let path = path.clone();
        let result = Arc::new(std::sync::OnceLock::new());
        let worker = result.clone();
        let wake = ctx.clone();
        let task = std::thread::Builder::new().name("filmcraft-numbered-drop".into()).spawn(move || {
            let first = std::panic::catch_unwind(|| first_frame(&path, &frame)).unwrap_or_else(|_| {
                log::warn!("Could not check a dropped picture for adjacent frames");
                None
            });
            let _ = worker.set(first);
            wake.request_repaint();
        });
        match task {
            Ok(_) => self.scan = Some(result),
            // A failed spawn is still a normal drop in its original position.
            Err(error) => log::warn!("Could not check a dropped picture for adjacent frames: {error}"),
        }
    }

    /// Returns false while the worker or the user's answer is outstanding. A question whose
    /// drop is no longer valid is closed without waiting for the answer.
    fn advance(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
        self.start_scan(ctx);
        let mut sequence = false;
        if let Some(scan) = &self.scan {
            let Some(first) = scan.get() else {
                return false;
            };
            if let Some(first) = first {
                if let Some(id) = self.dialog {
                    let Some(result) = dialogs::host(ctx).with(|host| host.take_by_id::<StandardPrompt>(id)) else {
                        if self.valid(app) {
                            return false;
                        }
                        dialogs::host(ctx).with(|host| {
                            host.cancel_by_id(ctx, id);
                            // the cancel files an answer nobody else takes
                            host.take_by_id::<StandardPrompt>(id);
                        });
                        Self::report_invalid(app);
                        return true;
                    };
                    match result {
                        DialogResult::Ok(answer) if answer.choice == PromptChoice::Proceed => {
                            self.paths = vec![first.clone()];
                            sequence = true;
                        }
                        DialogResult::Ok(answer) if answer.choice == PromptChoice::Alternate => {}
                        _ => return true,
                    }
                } else if self.valid(app) {
                    let file = self.paths.first().and_then(|path| std::path::Path::new(path).file_name()).and_then(|s| s.to_str()).unwrap_or_default();
                    let prompt = StandardPrompt::custom(tlf!("Import {file} as part of an image sequence?", file = file))
                        .title(tl!("Image Sequence"))
                        .button(PromptChoice::Proceed, tl!("Import Image Sequence"))
                        .button(PromptChoice::Alternate, tl!("Import Still"))
                        .button(PromptChoice::Cancel, tl!("Cancel"))
                        .automation_key("imageSequenceDrop")
                        .instance(("imageSequenceDrop", ctx.cumulative_pass_nr()));
                    self.dialog = Some(dialogs::host(ctx).with(|host| host.open_in(ctx, prompt)));
                    // the dialog host has already run in this pass
                    ctx.request_repaint();
                    return false;
                }
            }
        }
        self.apply(app, ctx, sequence);
        true
    }
}

pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    use crate::panels::clip_mismatch;
    if clip_mismatch::pending(ctx) {
        return;
    }
    let Some(mut queue) = ctx.data_mut(|data| data.remove_temp::<Queue>(queue_id())) else { return };
    if let Some(front) = queue.front_mut() {
        let empty = matches!(front.destination, Destination::EmptyTimeline) && app.session.active_sequence().is_none();
        // apply takes the paths once. A mismatch keeps that completed import
        // at the head until the held placement is answered or cancelled.
        if front.paths.is_empty() || front.advance(app, ctx) {
            // The dialog host has already run in this pass: this draws a prompt that
            // applying the drop opened, and moves on to the next drop.
            ctx.request_repaint();
            if !clip_mismatch::pending(ctx) {
                queue.pop_front();
                if empty && let Some(id) = app.session.state.active_sequence {
                    // Only this drop created the sequence. An external switch still
                    // fails validation, including after a later scan or dialog.
                    for later in &mut queue {
                        if matches!(later.destination, Destination::EmptyTimeline) && Arc::ptr_eq(&later.project, &app.session.project_instance) {
                            later.destination = Destination::Append(id);
                        }
                    }
                }
            }
        }
    }
    if !queue.is_empty() {
        ctx.data_mut(|data| data.insert_temp(queue_id(), queue));
    }
}

#[test]
fn numbered_drop_starts_at_its_own_run_of_frames() {
    let dir = tempfile::tempdir().unwrap();
    let path = |n: u64| dir.path().join(format!("shot_{n:04}.png")).to_string_lossy().to_string();
    // two runs, the second with missing frames, and a lone still
    for n in [1, 2, 3, 500, 501, 540, 541, 900] {
        std::fs::write(path(n), []).unwrap();
    }
    let start = |n| first_frame(&path(n), &Numbered::parse(&path(n)).unwrap());
    assert_eq!(start(3), Some(path(1)));
    assert_eq!(start(541), Some(path(500)));
    assert_eq!(start(500), Some(path(500)));
    assert_eq!(start(900), None);
}

#[test]
fn numbered_drop_cannot_overwrite_a_later_drop_at_the_same_time() {
    let ctx = egui::Context::default();
    crate::framework::install_headless(&ctx);
    let mut session = filmcraft_engine::Session::default();
    session.prefs.timeline.clip_mismatch_warning = false;
    session.execute("file.newSequence", serde_json::json!({"width":640,"height":360})).unwrap();
    let mut app = FilmcraftApp::new(session, &ctx);
    let dir = tempfile::tempdir().unwrap();
    let dest = Destination::Timeline(Spot { track: None, new_track: None, at: filmcraft_time::Tick::ZERO, cmd: false });
    for name in ["first0001.png", "later.png"] {
        let path = dir.path().join(name);
        image::RgbaImage::new(64, 36).save(&path).unwrap();
        assert!(defer(&mut app, &ctx, &[path.to_string_lossy().to_string()], dest.clone()));
    }
    // Hold the first scan incomplete while the second (plain) file is ready.
    let scan = Arc::new(std::sync::OnceLock::new());
    ctx.data_mut(|data| {
        let head = data.get_temp_mut_or_default::<Queue>(queue_id()).front_mut().unwrap();
        head.frame = None;
        head.scan = Some(scan.clone());
    });
    poll(&mut app, &ctx);
    assert!(app.session.active_sequence().unwrap().video_tracks[0].items.is_empty());
    scan.set(None).unwrap();
    for name in ["first0001.png", "later.png"] {
        poll(&mut app, &ctx);
        let clips = &app.session.active_sequence().unwrap().video_tracks[0].items;
        assert_eq!(clips.len(), 1);
        assert_eq!(app.session.project.item(clips[0].item).unwrap().name, name);
    }
}

#[test]
fn numbered_drop_queued_on_an_empty_timeline_appends_to_the_first_new_sequence() {
    let ctx = egui::Context::default();
    crate::framework::install_headless(&ctx);
    let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
    let dir = tempfile::tempdir().unwrap();
    for name in ["first0001.png", "middle.png", "later.png"] {
        let path = dir.path().join(name);
        image::RgbaImage::new(64, 36).save(&path).unwrap();
        assert!(defer(&mut app, &ctx, &[path.to_string_lossy().to_string()], Destination::EmptyTimeline));
    }
    // The first scan found a single still.
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Queue>(queue_id()).front_mut().unwrap().frame = None);
    for _ in 0..3 {
        poll(&mut app, &ctx);
    }
    let clips = &app.session.active_sequence().unwrap().video_tracks[0].items;
    assert_eq!(clips.len(), 3);
    assert!(clips.windows(2).all(|c| c[0].end() == c[1].start));
    assert_eq!(app.session.project.item(clips[2].item).unwrap().name, "later.png");
}

#[test]
fn numbered_drop_queued_behind_a_clip_mismatch_waits_for_the_held_edit() {
    use crate::panels::clip_mismatch;
    use filmcraft_time::Tick;
    for cancel in [false, true] {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let mut session = filmcraft_engine::Session::default();
        session.prefs.timeline.clip_mismatch_warning = true;
        session.execute("file.newSequence", serde_json::json!({"width":640,"height":360})).unwrap();
        let mut app = FilmcraftApp::new(session, &ctx);
        let before = app.session.project.items.len();
        let dir = tempfile::tempdir().unwrap();
        for name in ["first0001.png", "first0002.png", "later.png"] {
            image::RgbaImage::new(64, 36).save(dir.path().join(name)).unwrap();
        }
        for (name, at) in [("first0001.png", Tick::ZERO), ("later.png", Tick(filmcraft_time::TICKS_PER_SECOND))] {
            let dest = Destination::Timeline(Spot { track: None, new_track: None, at, cmd: false });
            assert!(defer(&mut app, &ctx, &[dir.path().join(name).to_string_lossy().to_string()], dest));
        }
        // Supply the finished scan, leaving the queue and both real prompts
        // to follow the same path as a drop handled by the application.
        ctx.data_mut(|data| {
            let head = data.get_temp_mut_or_default::<Queue>(queue_id()).front_mut().unwrap();
            head.frame = None;
            head.scan = Some(Arc::new(std::sync::OnceLock::from(head.paths.first().cloned())));
        });
        let queued = || ctx.data(|data| data.get_temp::<Queue>(queue_id()).map_or(0, |q| q.len()));
        let answer = |choice| {
            dialogs::host(&ctx).with(|host| {
                host.get_mut::<StandardPrompt>().unwrap().set_choice(choice);
                assert!(host.confirm::<StandardPrompt>(&ctx));
            });
        };
        poll(&mut app, &ctx);
        answer(PromptChoice::Proceed);
        poll(&mut app, &ctx);
        assert!(clip_mismatch::pending(&ctx));
        poll(&mut app, &ctx);
        assert_eq!(queued(), 2);
        assert_eq!(app.session.project.items.len(), before + 1);
        assert!(app.session.active_sequence().unwrap().video_tracks[0].items.is_empty());
        if cancel {
            assert!(dialogs::host(&ctx).with(|host| host.cancel::<StandardPrompt>(&ctx)));
        } else {
            answer(PromptChoice::Alternate);
        }
        clip_mismatch::poll(&mut app, &ctx);
        assert!(!clip_mismatch::pending(&ctx));
        poll(&mut app, &ctx);
        assert_eq!(queued(), 1);
        poll(&mut app, &ctx);
        assert_eq!(queued(), 0);
        assert_eq!(app.session.project.items.len(), before + 2);
        let clips = &app.session.active_sequence().unwrap().video_tracks[0].items;
        assert_eq!(clips.len(), if cancel { 1 } else { 2 });
        assert_eq!(app.session.project.item(clips.last().unwrap().item).unwrap().name, "later.png");
    }
}

#[test]
fn numbered_drop_question_closes_when_its_project_is_replaced() {
    let ctx = egui::Context::default();
    crate::framework::install_headless(&ctx);
    let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first0001.png");
    image::RgbaImage::new(64, 36).save(&path).unwrap();
    assert!(defer(&mut app, &ctx, &[path.to_string_lossy().to_string()], Destination::Bin));
    // Supply a finished scan that found a sequence.
    ctx.data_mut(|data| {
        let head = data.get_temp_mut_or_default::<Queue>(queue_id()).front_mut().unwrap();
        head.frame = None;
        head.scan = Some(Arc::new(std::sync::OnceLock::from(head.paths.first().cloned())));
    });
    let asking = || dialogs::host(&ctx).with(|host| host.is_open::<StandardPrompt>());
    poll(&mut app, &ctx);
    assert!(asking());
    app.session.project_instance = Arc::new(());
    poll(&mut app, &ctx);
    assert!(!asking());
    assert!(ctx.data(|data| data.get_temp::<Queue>(queue_id()).is_none()));
    assert!(!app.ui.status.is_empty());
}
