//! Sequence ▸ Select Clips by Frame Rate: a tick box for each frame rate the sequence's clips have besides its own.
//! Select puts the clips of the ticked rates into the selection.

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use filmcraft_engine::clip_ops::frame_rate_groups;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

const COMMAND: &str = "sequence.selectByFrameRate";
const KEY: &str = "selectByRate";

/// Open the window; with nothing to list, only say so on the status line.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let Some(seq) = app.session.active_sequence() else { return Err("no sequence is open".into()) };
    let sequence = seq.settings.frame_rate.label();
    let groups = frame_rate_groups(&app.session.project, seq);
    let locked: usize = groups.iter().map(|g| g.locked).sum();
    let rows: Vec<(String, String)> = groups
        .into_iter()
        .filter(|g| !g.clips.is_empty())
        .map(|g| {
            let text = match g.clips.len() {
                1 => tlf!("{rate} fps (1 clip)", rate = g.rate),
                n => tlf!("{rate} fps ({n} clips)", rate = g.rate, n = n),
            };
            (g.rate, text)
        })
        .collect();
    if rows.is_empty() {
        app.ui.status = if locked == 0 {
            tlf!("Every clip in this sequence has the sequence's frame rate ({rate} fps).", rate = sequence)
        } else {
            tlf!("The clips of another frame rate are on locked tracks ({n}).", n = locked)
        };
        return Ok(Value::Null);
    }
    let mut fields = DialogFields::new();
    for i in 0..rows.len() {
        fields.set(format!("rate.{i}"), FieldValue::Bool(true));
    }
    let head = tlf!("Sequence: {rate} fps", rate = sequence);
    let note = (locked > 0).then(|| tlf!("({n} on locked tracks)", n = locked));
    let shown = rows.clone();
    let form = HostedParamDialog::command(ctx, KEY, fields, move |fields| {
        let mut params = vec![Param::content_line("sequence", head.clone())];
        params.extend(shown.iter().enumerate().map(|(i, (_, text))| Param::new(format!("rate.{i}"), text.clone(), ParamKind::bool(false))));
        params.extend(note.clone().map(|note| Param::content_line("locked", note)));
        let any = (0..shown.len()).any(|i| fields.bool(&format!("rate.{i}")) == Some(true));
        ParamDialog::command(KEY, tl!("Select Clips by Frame Rate"), params)
            .ok_label(tl!("Select").into())
            .ok_enabled(any)
            .values(Bind::bound(fields))
            .shaped(command_forms::width(command_forms::CLIP_DIALOG))
    });
    let names = rows.into_iter().map(|row| row.0).collect();
    command_forms::open(app, ctx, form, Box::new(Owner { names })).map(|_| json!({"dialog": KEY}))
}

struct Owner {
    /// The command's name of each row's clips.
    names: Vec<String>,
}

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let ticked: Vec<&String> =
            self.names.iter().enumerate().filter(|(i, _)| result.fields.bool(&format!("rate.{i}")) == Some(true)).map(|(_, name)| name).collect();
        match app.session.execute(COMMAND, json!({"rates": ticked})) {
            Ok(answer) => {
                let n = answer["clips"].as_array().map_or(0, Vec::len);
                app.ui.status = if n == 1 { tl!("Selected 1 clip.").to_string() } else { tlf!("Selected {n} clips.", n = n) };
                Accepted::Close
            }
            Err(e) => Accepted::Refused(e.to_string()),
        }
    }
}
