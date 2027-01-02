//! Colour management forms for footage and sequences.

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use filmcraft_color::{ColorSpace, HlgSdr, WorkingSpace};
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use crate::FilmcraftApp;

const KEY: &str = "colorDialog";

enum ColorForm {
    /// The document epoch the form opened on and the footage it shows: another project has other footage under these ids.
    Interpret(u64, Vec<u64>),
    /// The sequence the form shows, as the document epoch and active sequence it opened on: `sequence.colorSettings`
    /// writes to the active sequence, so the form closes when that changes rather than write its values to another.
    Sequence(u64, Option<filmcraft_engine::project::ItemId>),
}

impl ColorForm {
    /// A form whose footage or sequence is no longer the one its command would write to.
    fn stale(&self, app: &FilmcraftApp) -> bool {
        match self {
            Self::Interpret(epoch, _) => *epoch != app.session.document_epoch,
            Self::Sequence(epoch, seq) => *epoch != app.session.document_epoch || *seq != app.session.state.active_sequence,
        }
    }
}

impl FormOwner for ColorForm {
    fn each_pass(&mut self, app: &mut FilmcraftApp, _: &egui::Context, _: &mut HostedParamDialog) -> ActionDone {
        if self.stale(app) { ActionDone::Close } else { ActionDone::Stay }
    }

    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        if self.stale(app) {
            return Accepted::Close;
        }
        let fields = &result.fields;
        let (command, params) = match self {
            Self::Interpret(_, items) => ("clip.interpretFootage", json!({"items": items, "colorSpace": fields.text("space").unwrap_or("auto")})),
            Self::Sequence(..) => (
                "sequence.colorSettings",
                json!({
                    "workingSpace": fields.text("working"),
                    "wideGamut": fields.bool("wideGamut"),
                    "autoToneMap": fields.bool("autoToneMap"),
                    "hlgSdr": fields.text("hlgSdr")
                }),
            ),
        };
        match app.session.execute(command, params) {
            Ok(_) => Accepted::Close,
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }
}

/// Opens colour interpretation for the requested or selected items.
pub fn open_interpret(app: &mut FilmcraftApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
    // the footage `clip.interpretFootage` takes, so that the form shows and changes the same
    let items: Vec<u64> = filmcraft_engine::color::footage_targets(&app.session, params).iter().map(|i| i.0).collect();
    if items.is_empty() {
        return Err("no footage selected".into());
    }
    let info = items.first().and_then(|i| app.session.execute("media.colorInfo", json!({"item": i})).ok());
    let current = info.as_ref().and_then(|v| v["override"].as_str()).unwrap_or("auto").to_owned();
    let detected = info.as_ref().and_then(|v| v["detectedLabel"].as_str()).unwrap_or("—");
    let n = items.len();
    let heading = if n == 1 { tlf!("Color Management · {n} item", n) } else { tlf!("Color Management · {n} items", n) };
    let detected = tlf!("Media colour space (from file metadata): {detected}", detected);
    let mut options = vec![("auto".into(), tl!("Use file metadata").into())];
    options.extend(ColorSpace::ALL.iter().map(|c| (c.id().to_owned(), c.label().into())));
    let rows = vec![
        Param::section(heading),
        Param::content_line("detected", detected),
        // Production's list scrolled in a view about a dozen spaces high, so the dialog stayed compact (row 1589).
        Param::new("space", tl!("Override media colour space:"), ParamKind::radio(options, Some(current))).options_scroll_after(12),
    ];
    let form = HostedParamDialog::command(ctx, KEY, DialogFields::new(), move |fields| {
        ParamDialog::command(KEY, tl!("Interpret Footage"), rows.clone()).values(Bind::bound(fields))
    });
    let owner = ColorForm::Interpret(app.session.document_epoch, items);
    command_forms::open(app, ctx, form, Box::new(owner))?;
    Ok(json!({"dialog": "interpretFootage"}))
}

/// Opens the active sequence's colour management form.
pub fn open_sequence(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let c = app.session.active_sequence().map(|q| q.settings.color).unwrap_or(filmcraft_color::ColorPipeline::REC709);
    let options = WorkingSpace::ALL.iter().map(|w| (w.id().to_owned(), w.label().into())).collect();
    let hlg_options = HlgSdr::ALL.iter().map(|h| (h.id().to_owned(), h.label().into())).collect();
    let rows = vec![
        Param::new("working", tl!("Working Color Space"), ParamKind::radio(options, Some(c.working.id().into()))),
        Param::new("wideGamut", tl!("Wide gamut color (composite in BT.2020)"), ParamKind::bool(c.wide_gamut)),
        Param::new("autoToneMap", tl!("Auto tone map media (HDR and log into SDR)"), ParamKind::bool(c.auto_tone_map)),
        Param::new("hlgSdr", tl!("HLG to SDR conversion:"), ParamKind::radio(hlg_options, Some(c.hlg_sdr.id().into()))),
    ];
    let form = HostedParamDialog::command(ctx, KEY, DialogFields::new(), move |fields| {
        ParamDialog::command(KEY, tl!("Sequence Color Management"), rows.clone()).values(Bind::bound(fields))
    });
    let owner = ColorForm::Sequence(app.session.document_epoch, app.session.state.active_sequence);
    command_forms::open(app, ctx, form, Box::new(owner))?;
    Ok(json!({"dialog": "sequenceColor"}))
}
