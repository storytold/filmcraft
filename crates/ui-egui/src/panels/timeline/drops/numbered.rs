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
    Timeline(Spot),
}

#[derive(Clone)]
struct DropRequest {
    project: Arc<()>,
    sequence: Option<ItemId>,
    bin: BinId,
    destination: Destination,
    still: String,
    first: Option<String>,
}

impl DropRequest {
    fn valid(&self, app: &FilmcraftApp) -> bool {
        if !Arc::ptr_eq(&self.project, &app.session.project_instance) || app.import_bin() != self.bin || app.session.prefs.media.import_image_sequences {
            return false;
        }
        match &self.destination {
            Destination::Bin => true,
            Destination::EmptyTimeline => app.session.active_sequence().is_none(),
            Destination::Timeline(spot) => {
                self.sequence == app.session.state.active_sequence
                    && app.session.active_sequence().is_some_and(|seq| spot.track.is_none_or(|id| seq.track(TrackId(id.0)).is_some()))
            }
        }
    }

    fn apply(self, app: &mut FilmcraftApp, ctx: &egui::Context, sequence: bool) {
        if !self.valid(app) {
            app.ui.status = tl!("The drop destination or import settings changed. Drop the file again.").into();
            return;
        }
        let path = if sequence {
            let Some(first) = self.first else { return };
            first
        } else {
            self.still
        };
        let items = app.import_paths_as(ctx, vec![path], sequence);
        match self.destination {
            Destination::Bin => {}
            Destination::EmptyTimeline => sequence_from(app, &items),
            Destination::Timeline(spot) => place_imported(app, ctx, &spot, &items),
        }
    }
}

/// A drop can be the middle or last frame. Use the importer's numbering
/// rules, including a width change from 9 to 10. Bound directory work and
/// keep only the first matching file, without decoding any pictures.
fn first_frame(path: &str, frame: &Numbered) -> Option<String> {
    let file = std::path::Path::new(path);
    if !file.is_file() {
        return None;
    }
    let name = file.file_name()?.to_str()?;
    let parent = file.parent()?;
    let mut first = frame.number;
    let mut start = path.to_owned();
    let mut another = false;
    let entries = std::fs::read_dir(if parent.as_os_str().is_empty() { std::path::Path::new(".") } else { parent }).ok()?;
    for entry in entries.take(100_000).flatten() {
        let sibling = entry.file_name();
        let Some(sibling) = sibling.to_str() else { continue };
        let Some(other) = Numbered::parse(sibling) else { continue };
        if other.number == frame.number || other.number.abs_diff(frame.number) > 1_000_000 {
            continue;
        }
        let matches = if other.number < frame.number { other.number_of(name).is_some() } else { frame.number_of(sibling).is_some() };
        if !matches || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        another = true;
        if other.number < first {
            first = other.number;
            start = format!("{}{sibling}", frame.dir);
        }
    }
    another.then_some(start)
}

fn ready() -> egui::Id {
    egui::Id::unique("filmcraft.numberedDrops")
}

/// True when the background check took responsibility for this drop.
pub(crate) fn defer(app: &mut FilmcraftApp, ctx: &egui::Context, paths: &[String], destination: Destination) -> bool {
    let [path] = paths else { return false };
    if cfg!(target_arch = "wasm32") || app.session.prefs.media.import_image_sequences {
        return false;
    }
    let Some(frame) = Numbered::parse(path) else { return false };
    app.ui.project_panel.sync_project(&app.session.project_instance);
    let mut request = DropRequest {
        project: app.session.project_instance.clone(),
        sequence: app.session.state.active_sequence,
        bin: app.import_bin(),
        destination,
        still: path.clone(),
        first: None,
    };
    let ctx = ctx.clone();
    let task = std::thread::Builder::new().name("filmcraft-numbered-drop".into()).spawn(move || {
        request.first = std::panic::catch_unwind(|| first_frame(&request.still, &frame)).unwrap_or_else(|_| {
            log::warn!("Could not check a dropped picture for adjacent frames");
            None
        });
        ctx.data_mut(|data| data.get_temp_mut_or_default::<Vec<DropRequest>>(ready()).push(request));
        ctx.request_repaint();
    });
    if let Err(error) = task {
        log::warn!("Could not check a dropped picture for adjacent frames: {error}");
        return false;
    }
    true
}

pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let key = egui::Id::unique("filmcraft.imageSequenceDrop");
    let mut ids = ctx.data_mut(|data| data.remove_temp::<Vec<egui::Id>>(key)).unwrap_or_default();
    let requests = ctx.data_mut(|data| data.remove_temp::<Vec<DropRequest>>(ready())).unwrap_or_default();
    for request in requests {
        if request.first.is_none() || !request.valid(app) {
            request.apply(app, ctx, false);
            continue;
        }
        let file = std::path::Path::new(&request.still).file_name().and_then(|s| s.to_str()).unwrap_or_default();
        let prompt = StandardPrompt::custom(tlf!("Import {file} as part of an image sequence?", file = file))
            .title(tl!("Image Sequence"))
            .button(PromptChoice::Proceed, tl!("Import Image Sequence"))
            .button(PromptChoice::Alternate, tl!("Import Still"))
            .button(PromptChoice::Cancel, tl!("Cancel"))
            .automation_key("imageSequenceDrop")
            .tag(request)
            .instance(("imageSequenceDrop", ctx.cumulative_pass_nr(), ids.len()));
        ids.push(dialogs::host(ctx).with(|host| host.open(prompt)));
    }
    ids.retain(|id| {
        let Some(result) = dialogs::host(ctx).with(|host| host.take_by_id::<StandardPrompt>(*id)) else { return true };
        if let DialogResult::Ok(mut answer) = result
            && matches!(answer.choice, PromptChoice::Proceed | PromptChoice::Alternate)
            && let Some(request) = answer.take_tag::<DropRequest>()
        {
            request.apply(app, ctx, answer.choice == PromptChoice::Proceed);
        }
        false
    });
    if !ids.is_empty() {
        ctx.data_mut(|data| data.insert_temp(key, ids));
    }
}
