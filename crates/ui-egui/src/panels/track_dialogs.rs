//! Hosted forms for adding and deleting sequence tracks.

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use serde_json::{Map, Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

struct AddTracks;

impl FormOwner for AddTracks {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let amount = |kind: &str| fields.int(&format!("{kind}.amount")).unwrap_or(0);
        if ["video", "audio", "submix"].iter().all(|kind| amount(kind) == 0) {
            return Accepted::Close;
        }
        let placement = |kind: &str| fields.text(&format!("{kind}.placement")).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let params = json!({
            "video": amount("video"), "videoAfter": placement("video"),
            "audio": amount("audio"), "audioAfter": placement("audio"), "audioType": fields.text("audio.type").unwrap_or("standard"),
            "submix": amount("submix"), "submixAfter": placement("submix"), "submixType": fields.text("submix.type").unwrap_or("stereo"),
        });
        match app.session.execute("sequence.addTracks", params) {
            Ok(_) => Accepted::Close,
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }
}

/// The Delete Tracks form of `sequence`, whose tracks it lists.
struct DeleteTracks {
    sequence: filmcraft_engine::project::ItemId,
}

impl FormOwner for DeleteTracks {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        // The command deletes from the active sequence: with another one active, the track picked here
        // would be that sequence's track of the same name.
        if app.session.state.active_sequence != Some(self.sequence) {
            return Accepted::Refused(tl!("These tracks belong to a sequence that is no longer active. Make it active again, or cancel.").into());
        }
        let fields = &result.fields;
        let mut params = Map::new();
        for kind in ["video", "audio", "captions"] {
            if fields.bool(kind).unwrap_or(false) {
                params.insert(kind.into(), json!(fields.text(&format!("{kind}.target")).unwrap_or("empty")));
            }
        }
        if params.is_empty() {
            return Accepted::Close;
        }
        match app.session.execute("sequence.deleteTracks", Value::Object(params)) {
            Ok(_) => Accepted::Close,
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }
}

/// Open the Add Tracks form for the active sequence.
pub(crate) fn open_add(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(seq) = app.session.active_sequence() else { return };
    let names = |tracks: &[filmcraft_engine::project::Track]| tracks.iter().map(|track| track.name.clone()).collect::<Vec<_>>();
    let groups = [
        ("video", tl!("Add video tracks"), names(&seq.video_tracks)),
        ("audio", tl!("Add audio tracks"), names(&seq.audio_tracks)),
        ("submix", tl!("Add audio submix tracks"), names(&seq.submix_tracks)),
    ];
    let mut params = Vec::new();
    for (kind, title, tracks) in groups {
        // Production framed each group's rows in a box with its title.
        params.push(Param::framed(title));
        let amount = if kind == "submix" { 0 } else { 1 };
        params.push(Param::new(format!("{kind}.amount"), crate::i18n::tr_ctx("tracks", "Amount"), ParamKind::int(Some(0), Some(99), amount)));
        // Placement n means n existing tracks precede the new tracks: 0 is before the first,
        // and 1 is after the first.
        let mut options = vec![("0".to_string(), tl!("Before First Track").into())];
        options.extend(tracks.iter().enumerate().map(|(index, name)| ((index + 1).to_string(), tlf!("After {name}", name).into())));
        let placement = Param::new(format!("{kind}.placement"), tl!("Placement"), ParamKind::choice(options, Some(tracks.len().to_string())));
        params.push(if tracks.is_empty() { placement.disabled() } else { placement });
        if kind != "video" {
            let first = if kind == "audio" { ("standard", tl!("Standard")) } else { ("stereo", tl!("Stereo")) };
            let options = [first, ("5.1", "5.1"), ("adaptive", tl!("Adaptive")), ("mono", tl!("Mono"))]
                .into_iter()
                .map(|(id, label)| (id.to_string(), label.into()))
                .collect();
            params.push(Param::new(format!("{kind}.type"), tl!("Track type"), ParamKind::choice(options, Some(first.0.into()))));
        }
    }
    params.push(Param::section_end("groupsEnd"));
    let form = HostedParamDialog::command(ctx, "addTracks", DialogFields::new(), move |fields| {
        // Production's window stood 320 px wide, its footer at the end edge (`dialogs::END_FOOTERS`).
        ParamDialog::command("addTracks", tl!("Add Tracks"), params.clone())
            .values(Bind::bound(fields))
            .shaped(command_forms::width(craft::ui::contract::LeastWidth::Points(304)))
    });
    // The menu route answers for the opener; a refused open leaves nothing to show.
    let _ = command_forms::open(app, ctx, form, Box::new(AddTracks));
}

/// Open the Delete Tracks form for the active sequence.
pub(crate) fn open_delete(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(sequence) = app.session.state.active_sequence else { return };
    let Some(seq) = app.session.active_sequence() else { return };
    let groups = [
        ("video", tl!("Video Tracks"), tl!("Delete Video Tracks"), "V", seq.video_tracks.len()),
        ("audio", tl!("Audio Tracks"), tl!("Delete Audio Tracks"), "A", seq.audio_tracks.len()),
        ("captions", tl!("Caption Tracks"), tl!("Delete Caption Tracks"), "C", seq.caption_tracks.len()),
    ];
    let mut params = Vec::new();
    for (kind, title, label, prefix, count) in groups {
        if count == 0 {
            continue;
        }
        params.push(Param::section(title));
        params.push(Param::new(kind, label, ParamKind::bool(false)));
        let mut options = vec![("empty".to_string(), tl!("All Empty Tracks").into())];
        options.extend((1..=count).map(|index| {
            let name = format!("{prefix}{index}");
            (name.clone(), name.into())
        }));
        // Production indented each choice under its check box's label.
        params.push(Param::new(format!("{kind}.target"), "", ParamKind::choice(options, Some("empty".into()))).enabled_when(kind, true).under_row(kind));
    }
    let form = HostedParamDialog::command(ctx, "deleteTracks", DialogFields::new(), move |fields| {
        let ready = ["video", "audio", "captions"].iter().any(|kind| fields.bool(kind).unwrap_or(false));
        // Production accented Delete Tracks' OK, in a window 340 px wide.
        ParamDialog::command("deleteTracks", tl!("Delete Tracks"), params.clone())
            .ok_enabled(ready)
            .values(Bind::bound(fields))
            .accent_ok(true)
            .shaped(command_forms::width(craft::ui::contract::LeastWidth::Points(324)))
    });
    let _ = command_forms::open(app, ctx, form, Box::new(DeleteTracks { sequence }));
}
