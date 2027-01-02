//! Text layer type and styling options.

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use filmcraft_project::EffectInstance;
use filmcraft_time::Tick;
use serde_json::json;

use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};

use crate::panels::graphics::session;

struct TextPropsForm {
    clip: u64,
    layer: usize,
    kind_was: &'static str,
    ligatures_was: bool,
}

impl FormOwner for TextPropsForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let kind = fields.text("type").unwrap_or(self.kind_was);
        // only a changed type: vertical text, always point text, refuses even its own type
        if kind != self.kind_was
            && let Err(error) = app.session.execute("graphics.setTextType", json!({"clip": self.clip, "layer": self.layer, "type": kind}))
        {
            app.ui.status = error.to_string();
        }
        let ligatures = fields.bool("ligatures").unwrap_or(self.ligatures_was);
        if ligatures != self.ligatures_was
            && let Err(error) = app.session.execute("graphics.set", json!({"clip": self.clip, "layer": self.layer, "props": {"ligatures": ligatures}}))
        {
            app.ui.status = error.to_string();
        }
        session::end(app);
        Accepted::Close
    }
}

/// Open the text properties for a graphic layer at the playhead.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, clip: u64, layer: usize, e: &EffectInstance, mt: Tick) {
    let value = |id: &str| e.params.get(id).map(|p| p.value_at(mt)).or_else(|| e.def().and_then(|d| d.param(id)).map(|d| d.default.clone()));
    let vertical = value("vertical").and_then(|v| v.as_bool()).unwrap_or(false);
    let paragraph = value("box_width").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0 && !vertical;
    let ligatures = value("ligatures").and_then(|v| v.as_bool()).unwrap_or(false);
    let kind = if paragraph { "paragraph" } else { "point" };
    let mut fields = DialogFields::new();
    fields.set("type", kind);
    fields.set("ligatures", ligatures);
    let form = HostedParamDialog::command(ctx, "graphics.textProperties", fields, move |fields| {
        let mut choice = Param::new(
            "type",
            tl!("Text Layer Type"),
            ParamKind::choice(vec![("point".into(), tl!("Point Text").into()), ("paragraph".into(), tl!("Paragraph Text").into())], Some(kind.into())),
        );
        if vertical {
            choice = choice.disabled_option("paragraph", tl!("Vertical text cannot wrap in a box"));
        }
        ParamDialog::command(
            "graphics.textProperties",
            tl!("Text Properties"),
            vec![choice, Param::section(tl!("Text Styling")), Param::new("ligatures", tl!("Ligatures"), ParamKind::bool(ligatures))],
        )
        .values(Bind::bound(fields))
    })
    .instance((clip, layer));
    if let Err(error) = command_forms::open(app, ctx, form, Box::new(TextPropsForm { clip, layer, kind_was: kind, ligatures_was: ligatures })) {
        app.ui.status = error;
    }
}
