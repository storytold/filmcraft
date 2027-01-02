//! Color Grading panel: Basic Correction, Creative, Curves (RGB + hue curves), Color Wheels,
//! HSL Secondary, Vignette — editing the selected clip's Color Grading effect through engine commands.
//!
//! In an HDR sequence (Rec. 2100 PQ / HLG working space) Basic Correction shows HDR White and
//! HDR Specular and Curves shows HDR Range (cd/m²): the sliders and curves then span 0 … that
//! many nits (see `filmcraft_color::grade`). Automation ids for those and HSL Secondary ▸ Refine:
//! `lumetri.param.<id>` (`hdr_white`, `hdr_specular`, `curves_hdr_range`, `hsl_denoise`,
//! `hsl_blur`); Color Wheels: `lumetri.wheel.<param>` (`wheel_shadows`, `wheel_midtones`,
//! `wheel_highlights`); Color Match: `lumetri.match.comparisonView` (toggles the Program monitor's
//! Comparison View, whose reference frame Apply Match then uses).

use egui::{Color32, Rect};
use filmcraft_project::{ClipId, EffectInstance, ParamValue};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;

fn selected(app: &FilmcraftApp) -> Option<(ClipId, filmcraft_project::TrackItem)> {
    let seq = app.session.active_sequence()?;
    app.session.state.selection.iter().find_map(|c| {
        let (tid, it) = seq.find_item(*c)?;
        (seq.track(tid)?.kind == filmcraft_project::TrackKind::Video).then(|| (*c, it.clone()))
    })
}

/// The shown video clip when it has an enabled Color Grading effect.
pub(crate) fn graded_clip(app: &FilmcraftApp) -> Option<ClipId> {
    selected(app).filter(|(_, item)| item.effects.iter().any(|effect| effect.enabled && effect.effect == "lumetri")).map(|(clip, _)| clip)
}

/// The engine commands of the Color Grading panel's menu; the app catalog names them, as they take a file.
pub(crate) const PANEL_COMMANDS: &[&str] = &["lumetri.exportCube"];

/// The Color Grading panel's command rows.
pub(crate) fn panel_rows(app: &FilmcraftApp) -> Vec<craft::ui::menu::PanelRow> {
    use craft::keymap::CommandRef;
    use craft::ui::menu::PanelRow;

    // command_states answers lumetri.exportCube through graded_clip
    let params = graded_clip(app).map_or(Value::Null, |clip| json!({"clip": clip.0}));
    vec![PanelRow::keyed("exportCube", PanelRow::Command(CommandRef::with_params("lumetri.exportCube", params)))]
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    use craft::ui::contract::{Pad, ShowContainer as _};
    use craft::ui::layout_components::Stack;

    // The panel's content keeps the panel padding from its edges, as production's did.
    Stack::new().fill().pad(Pad::Regular).show_at(ui, rect, |ui, _| panel_body(app, ui));
}

/// The three tonal-range wheels: equal columns.
static THIRDS: &[craft::behavior::ColumnWidth] =
    &[craft::behavior::ColumnWidth::fill(1.0), craft::behavior::ColumnWidth::fill(1.0), craft::behavior::ColumnWidth::fill(1.0)];

fn panel_body(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::behavior::cursor::IconId;
    use craft::ui::buttons::{Button, ToggleButton};
    use craft::ui::contract::Gap;
    use craft::ui::contract::{Bind, Props as _, Scroll, Show as _, ShowContainer as _};
    use craft::ui::display::{Elide, Shade, Text};
    use craft::ui::layout::RowAlign;
    use craft::ui::layout_components::{Grid, Row, Stack};
    use craft::ui::primitives::IconSpec;

    let Some((clip, it)) = selected(app) else {
        craft::ui::notices::Notice::new(craft::theme::variant::Tone::Neutral, tl!("(no clip selected)"))
            .layout(craft::ui::notices::NoticeLayout::Centred)
            .sizing(craft::ui::contract::Sizing::Fill)
            .show(ui);
        return;
    };
    let Some(idx) = it.effects.iter().position(|e| e.effect == "lumetri") else {
        Text::new(tlf!("Master · {name}", name = it.name)).shade(Shade::Muted).elide(Elide::End).show(ui);
        if Button::new(tl!("Add Color Grading to clip")).automation_key("lumetri.add").show(ui).clicked()
            && let Err(err) = app.session.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"}))
        {
            app.ui.status = err.to_string();
        }
        return;
    };
    let e = it.effects[idx].clone();
    // HDR mode: the sequence's working space is Rec. 2100 PQ or HLG
    let hdr = app.session.active_sequence().is_some_and(|q| q.settings.color.working.is_hdr());
    let mt = crate::panels::effect_controls::effect_time_now(&it, app.session.playhead(), app.session.sequence_rate());
    // The clip's name at the start and the fx toggle at the end of the row, as production's.
    Row::new().fill_width().align(RowAlign::SpaceBetween).show(ui, |ui, _| {
        Text::new(tlf!("Master · {name}", name = it.name)).shade(Shade::Muted).elide(Elide::End).show(ui);
        let fx = ToggleButton::new(tl!("Color Grading"), Bind::given(e.enabled))
            .icon(IconSpec::svg(IconId::new("fx_off")))
            .on_icon(IconSpec::svg(IconId::new("fx_large")))
            .icon_only()
            .automation_key("lumetri.enabled")
            .show(ui);
        if fx.value().is_some()
            && let Err(err) = app.session.execute("effects.toggleEnabled", json!({"clip": clip.0, "index": idx}))
        {
            app.ui.status = err.to_string();
        }
    });
    Stack::new().fill().scroll(Scroll::vertical()).show(ui, |ui, _| {
        grade_section(ui, app, &e, ("Basic Correction", "basic_on", "basic"), clip, |ui, app| {
            lut_select(ui, app, &e, "input_lut", tl!("Input LUT"), (true, clip));
            subheading(ui, tl!("Color"));
            param_slider(ui, app, (&e, mt), "temperature", tl!("Temperature"), Some(Ramp::Temp), (clip, idx));
            param_slider(ui, app, (&e, mt), "tint", tl!("Tint"), Some(Ramp::Tint), (clip, idx));
            param_slider(ui, app, (&e, mt), "saturation", tl!("Saturation"), None, (clip, idx));
            subheading(ui, tl!("Light"));
            for (id, label) in [
                ("exposure", tl!("Exposure")),
                ("contrast", tl!("Contrast")),
                ("highlights", tl!("Highlights")),
                ("shadows", tl!("Shadows")),
                ("whites", tl!("Whites")),
                ("blacks", tl!("Blacks")),
            ] {
                param_slider(ui, app, (&e, mt), id, label, None, (clip, idx));
            }
            if hdr {
                subheading(ui, tl!("HDR"));
                for (id, label) in [("hdr_white", tl!("HDR White")), ("hdr_specular", tl!("HDR Specular"))] {
                    param_slider(ui, app, (&e, mt), id, label, None, (clip, idx));
                }
            }
        });
        grade_section(ui, app, &e, ("Creative", "creative_on", "creative"), clip, |ui, app| {
            let look = match e.param("look").map(|p| &p.value) {
                Some(ParamValue::Choice(c)) => *c as usize,
                _ => 0,
            };
            let opts = filmcraft_project::find_effect("lumetri")
                .and_then(|d| d.param("look"))
                .and_then(|p| if let filmcraft_project::ParamKind::Choice(o) = p.kind { Some(o) } else { None })
                .unwrap_or(&[]);
            choice(ui, app, (clip, idx), "look", tl!("Look"), look, &opts.iter().map(|s| crate::i18n::t(s).to_string()).collect::<Vec<_>>());
            lut_select(ui, app, &e, "look_lut", tl!("Look LUT"), (false, clip));
            param_slider(ui, app, (&e, mt), "look_intensity", tl!("Intensity"), None, (clip, idx));
            subheading(ui, tl!("Adjustments"));
            for (id, label) in
                [("faded_film", tl!("Faded Film")), ("sharpen", tl!("Sharpen")), ("vibrance", tl!("Vibrance")), ("creative_sat", tl!("Saturation"))]
            {
                param_slider(ui, app, (&e, mt), id, label, None, (clip, idx));
            }
        });
        grade_section(ui, app, &e, ("Curves", "curves_on", "curves"), clip, |ui, app| {
            subheading(ui, tl!("RGB Curves"));
            {
                use craft::theme::Srgba;
                use craft::ui::choice::{RadioGroup, Swatch};
                use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
                // The channels are radio dots, as production's: small round wells, the picked one ringed clear of its dot.
                let channels = [
                    (tl!("Luma"), Srgba::rgb(1.0, 1.0, 1.0)),
                    (tl!("Red"), Srgba::rgb(230.0 / 255.0, 70.0 / 255.0, 70.0 / 255.0)),
                    (tl!("Green"), Srgba::rgb(80.0 / 255.0, 200.0 / 255.0, 90.0 / 255.0)),
                    (tl!("Blue"), Srgba::rgb(80.0 / 255.0, 130.0 / 255.0, 250.0 / 255.0)),
                ];
                RadioGroup::new(tl!("Channel"), Bind::bound(&mut app.ui.lumetri.curve_channel)).show(ui, |ui, _| {
                    Row::new().show(ui, |ui, _| {
                        for (n, (name, color)) in channels.into_iter().enumerate() {
                            Swatch::new(name, color).dot().member(n).automation_key(format!("lumetri.curveChannel.{n}")).show(ui);
                        }
                    });
                });
            }
            let (id, label) = [("curve_luma", tl!("Luma")), ("curve_red", tl!("Red")), ("curve_green", tl!("Green")), ("curve_blue", tl!("Blue"))]
                [app.ui.lumetri.curve_channel.min(3)];
            curve_graph(ui, app, &e, (id, label, false), (clip, idx));
            if hdr {
                param_slider(ui, app, (&e, mt), "curves_hdr_range", tl!("HDR Range"), None, (clip, idx));
            }
            subheading(ui, tl!("Hue Saturation Curves"));
            for (id, label) in [
                ("hue_vs_sat", tl!("Hue vs Sat")),
                ("hue_vs_hue", tl!("Hue vs Hue")),
                ("hue_vs_luma", tl!("Hue vs Luma")),
                ("luma_vs_sat", tl!("Luma vs Sat")),
                ("sat_vs_sat", tl!("Sat vs Sat")),
            ] {
                craft::ui::display::Text::new(label).shade(craft::ui::display::Shade::Muted).show(ui);
                curve_graph(ui, app, &e, (id, label, true), (clip, idx));
            }
        });
        grade_section(ui, app, &e, ("Color Wheels & Match", "wheels_on", "wheels"), clip, |ui, app| {
            // Three equal columns, each wheel as wide as its column lets it be: a narrow panel shrinks the wheels.
            Grid::new(THIRDS).gap(Gap::Section).show(ui, |ui, _| {
                for (id, lid, label) in [
                    ("wheel_shadows", "wheel_shadows_l", tl!("Shadows")),
                    ("wheel_midtones", "wheel_midtones_l", tl!("Midtones")),
                    ("wheel_highlights", "wheel_highlights_l", tl!("Highlights")),
                ] {
                    Stack::new().fill_width().show(ui, |ui, _| {
                        Text::new(label).shade(Shade::Muted).show(ui);
                        balance_wheel(ui, app, (&e, mt), (id, lid, label), (clip, idx));
                    });
                }
            });
            match_controls(ui, app, clip);
        });
        grade_section(ui, app, &e, ("HSL Secondary", "hsl_on", "hsl"), clip, |ui, app| {
            subheading(ui, tl!("Key"));
            param_slider(ui, app, (&e, mt), "hsl_hue", tl!("Hue"), Some(Ramp::Hue), (clip, idx));
            for (id, label) in [
                ("hsl_hue_range", tl!("Hue Range")),
                ("hsl_sat_min", tl!("Saturation Min")),
                ("hsl_luma_min", tl!("Luma Min")),
                ("hsl_luma_max", tl!("Luma Max")),
                ("hsl_soft", tl!("Soften")),
            ] {
                param_slider(ui, app, (&e, mt), id, label, None, (clip, idx));
            }
            let mask = match e.param("hsl_show_mask").map(|p| &p.value) {
                Some(ParamValue::Choice(c)) => *c as usize,
                _ => 0,
            };
            choice(
                ui,
                app,
                (clip, idx),
                "hsl_show_mask",
                tl!("Show Mask"),
                mask,
                &[tl!("Off").into(), tl!("Color/Gray").into(), tl!("Color/Black").into(), tl!("White/Black").into()],
            );
            subheading(ui, tl!("Refine"));
            for (id, label) in [("hsl_denoise", tl!("Denoise")), ("hsl_blur", tl!("Blur"))] {
                param_slider(ui, app, (&e, mt), id, label, None, (clip, idx));
            }
            subheading(ui, tl!("Correction"));
            param_slider(ui, app, (&e, mt), "hsl_temp", tl!("Temperature"), Some(Ramp::Temp), (clip, idx));
            param_slider(ui, app, (&e, mt), "hsl_tint", tl!("Tint"), Some(Ramp::Tint), (clip, idx));
            param_slider(ui, app, (&e, mt), "hsl_sat", tl!("Saturation"), None, (clip, idx));
            param_slider(ui, app, (&e, mt), "hsl_hue_shift", tl!("Hue Shift"), Some(Ramp::Hue), (clip, idx));
        });
        grade_section(ui, app, &e, ("Vignette", "vignette_on", "vignette"), clip, |ui, app| {
            for (id, label) in [
                ("vignette_amount", tl!("Amount")),
                ("vignette_midpoint", tl!("Midpoint")),
                ("vignette_roundness", tl!("Roundness")),
                ("vignette_feather", tl!("Feather")),
            ] {
                param_slider(ui, app, (&e, mt), id, label, None, (clip, idx));
            }
        });
    });
}

fn grade_section(
    ui: &mut egui::Ui,
    app: &mut FilmcraftApp,
    e: &EffectInstance,
    names: (&str, &str, &str),
    clip: ClipId,
    mut body: impl FnMut(&mut egui::Ui, &mut FilmcraftApp),
) {
    use craft::ui::choice::Switch;
    use craft::ui::contract::{Bind, LabelKind, Props as _, Show as _, ShowContainer as _, SideLabel, Sizing};
    use craft::ui::form::Field;
    use craft::ui::sections::Section;

    let (name, param, engine_name) = names;
    let key = format!("lumetri2:{name}");
    let original = !app.ui.collapsed_fx.contains(&key) && (name == "Basic Correction" || app.ui.expanded_fx.contains(&key));
    let mut open = original;
    let original_on = e.param(param).and_then(|p| p.value.as_bool()).unwrap_or(param != "hsl_on");
    let mut on = original_on;
    // Production's grade sections are panel sections under a rule, taller than its section buttons.
    Section::new(crate::i18n::t(name).to_string())
        .strength(craft::ui::sections::HeaderStrength::Strong)
        .open(Bind::bound(&mut open))
        .automation_key(format!("lumetri.section.{name}"))
        .controls(|ui, _| {
            // The section's heading is the switch's visible label: the switch names itself without showing it again.
            Field::new(tlf!("{name} on/off", name = crate::i18n::t(name)))
                .side(SideLabel::new().kind(LabelKind::Hidden))
                .sizing(Sizing::Content)
                .show(ui, |ui, _| Switch::new(Bind::bound(&mut on)).automation_key(format!("lumetri.switch.{name}")).show(ui));
        })
        // The section's rows share one label column, so its sliders and pickers start at one edge.
        .show(ui, |ui, _| {
            craft::ui::form::FieldGroup::new(crate::i18n::t(name).to_string())
                .labels(craft::ui::contract::LabelScheme::Inspector)
                .show(ui, |ui, _| body(ui, app));
        });
    if open != original {
        if open {
            app.ui.collapsed_fx.retain(|k| k != &key);
            if !app.ui.expanded_fx.contains(&key) {
                app.ui.expanded_fx.push(key);
            }
        } else {
            app.ui.expanded_fx.retain(|k| k != &key);
            if !app.ui.collapsed_fx.contains(&key) {
                app.ui.collapsed_fx.push(key);
            }
        }
    }
    if on != original_on
        && let Err(err) = app.session.execute("lumetri.setSection", json!({"clip": clip.0, "section": engine_name}))
    {
        app.ui.status = err.to_string();
    }
}

fn choice(ui: &mut egui::Ui, app: &mut FilmcraftApp, target: (ClipId, usize), id: &str, label: &str, current: usize, labels: &[String]) {
    use craft::ui::contract::{Bind, Entry, Show as _, ShowContainer as _};
    use craft::ui::form::Field;
    use craft::ui::pickers::Select;

    let (clip, idx) = target;
    let entries: Vec<_> = labels.iter().enumerate().map(|(i, label)| Entry::new(i, label.clone())).collect();
    let response =
        Field::new(label.to_string()).show(ui, |ui, _| Select::new(label.to_string(), Bind::given(current), &entries).placeholder(tl!("None")).show(ui));
    if let Some(value) = response.inner.and_then(|output| output.value().copied())
        && let Err(err) = app.session.execute("effects.setParam", json!({"clip": clip.0, "effect": idx, "param": id, "value": value}))
    {
        app.ui.status = err.to_string();
    }
}

/// The LUT choice for one section.
fn lut_select(ui: &mut egui::Ui, app: &mut FilmcraftApp, e: &EffectInstance, param: &str, label: &str, target: (bool, ClipId)) {
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
    use craft::ui::form::Field;
    use craft::ui::pickers::Select;

    let (input, clip) = target;
    let current = match e.param(param).map(|p| &p.value) {
        Some(ParamValue::Text(s)) => s.clone(),
        _ => String::new(),
    };
    let entries = lut_entries(app, input);
    let current_label = filmcraft_render::luts::label(Some(&app.session.project), &current);
    let shown = Field::new(label.to_string()).show(ui, |ui, _| {
        Select::new(label.to_string(), Bind::given(LutPick::Lut(current.clone())), &entries)
            .placeholder(current_label.clone())
            .automation_key(format!("lumetri.{param}"))
            .show(ui)
    });
    if let Some(pick) = shown.inner.and_then(|response| response.value().cloned()) {
        let command = if input { "lumetri.setInputLut" } else { "lumetri.setLook" };
        match pick {
            LutPick::Lut(reference) => {
                if let Err(err) = app.session.execute(command, json!({"lut": reference, "clip": clip.0})) {
                    app.ui.status = err.to_string();
                }
            }
            LutPick::Browse => browse_slot(app, command, clip),
        }
    }
}

fn browse_slot(app: &mut FilmcraftApp, command: &'static str, clip: ClipId) {
    let label = if command == "lumetri.setInputLut" { "Input LUT" } else { "Creative Look" };
    browse_luts(app, move |app, file| {
        // The import and the slot are one undo step, and a clip that is gone leaves the library as it was.
        let result = app.session.edit_group(label, |session| match file {
            SingleLut::Path(path) => session.execute(command, json!({"path": path, "clip": clip.0})),
            file => {
                let lut = file.import(session)?;
                session.execute(command, json!({"lut": lut, "clip": clip.0}))
            }
        });
        if let Err(err) = result {
            app.ui.status = err.to_string();
        }
    });
}

pub(crate) enum SingleLut {
    Path(String),
    Contents(Value),
}

impl SingleLut {
    /// Import and return the library reference for this slot.
    pub(crate) fn import(self, session: &mut filmcraft_engine::Session) -> filmcraft_engine::Result<Value> {
        match self {
            Self::Path(path) => Ok(session.execute("lut.import", json!({"path": path}))?["ref"].clone()),
            Self::Contents(params) => Ok(session.execute("lut.import", params)?["luts"][0]["ref"].clone()),
        }
    }
}

/// One file goes to the slot's handler so it can check its target before importing.
/// Several go straight to the library in one edit, leaving the slot alone.
pub(crate) fn browse_luts(app: &mut FilmcraftApp, apply_one: impl FnOnce(&mut FilmcraftApp, SingleLut) + Send + 'static) {
    use craft::host::{PickRequest, Picked};

    let epoch = app.session.document_epoch;
    let request = PickRequest::open_many("lut").filter(tl!("LUT"), &["cube", "3dl"]);
    app.pick_ui(request, move |app, picked| {
        if app.session.document_epoch != epoch {
            return;
        }
        let mut import = json!({});
        match picked {
            Picked::Paths(paths) if !paths.is_empty() => {
                if let [path] = paths.as_slice() {
                    return apply_one(app, SingleLut::Path(path.to_string_lossy().into_owned()));
                }
                import["paths"] = paths.iter().map(|p| Value::from(p.to_string_lossy().into_owned())).collect();
            }
            // A normal browser pick returns the bytes here. File › Import requests handles instead.
            Picked::Contents(files) if !files.is_empty() => {
                let mut batch = Vec::with_capacity(files.len());
                for (name, bytes) in files {
                    let text = match String::from_utf8(bytes) {
                        Ok(text) => text,
                        Err(err) => {
                            app.ui.status = format!("{name}: {err}");
                            return;
                        }
                    };
                    let mut file = json!({"name": name});
                    file["text"] = Value::String(text);
                    batch.push(file);
                }
                let single = batch.len() == 1;
                import["files"] = Value::Array(batch);
                if single {
                    return apply_one(app, SingleLut::Contents(import));
                }
            }
            _ => return,
        }
        match app.session.execute("lut.import", import) {
            Ok(result) => app.ui.status = tlf!("Imported {n} LUTs", n = result["imported"]),
            Err(err) => app.ui.status = err.to_string(),
        }
    });
}

/// A LUT reference or a request to browse for one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LutPick {
    /// A LUT reference (`builtin:<id>`, `lib:<id>`), or "" for None.
    Lut(String),
    /// Browse…: pick .cube / .3dl files.
    Browse,
}

/// The available LUT references and the file browser action.
pub(crate) fn lut_entries(app: &FilmcraftApp, input: bool) -> Vec<craft::ui::contract::Entry<LutPick>> {
    use craft::ui::contract::Entry;

    let mut entries = vec![Entry::new(LutPick::Lut(String::new()), tl!("None").to_string()).key("lut.none")];
    let builtins: Vec<&filmcraft_render::luts::Builtin> = if input {
        filmcraft_render::luts::input_builtins().collect()
    } else {
        filmcraft_render::luts::builtins().iter().filter(|b| b.id.starts_with("look-")).collect()
    };
    entries.extend(builtins.into_iter().map(|b| {
        let reference = format!("builtin:{}", b.id);
        Entry::new(LutPick::Lut(reference.clone()), b.label.clone()).key(format!("lut.{reference}"))
    }));
    entries.extend(app.session.project.luts.iter().map(|lut| {
        let reference = format!("lib:{}", lut.id);
        Entry::new(LutPick::Lut(reference.clone()), lut.name.clone()).key(format!("lut.{reference}"))
    }));
    entries.push(Entry::separator());
    entries.push(Entry::new(LutPick::Browse, tl!("Browse…").to_string()).key("browse").stepped(false));
    entries
}

fn subheading(ui: &mut egui::Ui, name: &str) {
    use craft::ui::contract::Show as _;
    use craft::ui::display::Text;
    use craft::ui::style::TypeRole;

    // Production's sub-headings within a section ('RGB Curves', 'Color Match') are body text in the text ink, regular
    // weight under the bold section header (row 1814).
    Text::new(name.to_string()).role(TypeRole::Body).show(ui);
}

#[derive(Clone, Copy)]
enum Ramp {
    Temp,
    Tint,
    Hue,
}

/// A parameter's soft slider range and its full typed range.
fn param_slider(
    ui: &mut egui::Ui,
    app: &mut FilmcraftApp,
    effect: (&EffectInstance, Tick),
    id: &str,
    label: &str,
    grad: Option<Ramp>,
    target: (ClipId, usize),
) -> Rect {
    use craft::imaging::ui::ToneRamp;
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Sizing};
    use craft::ui::form::{Field, FieldDecimals, SliderField, SliderFieldLayout};
    use craft::ui::style::DataColor;
    use craft::ui::text::FieldLook;
    use craft::ui::value_drag::TrackFace;

    let (e, mt) = effect;
    let (clip, idx) = target;
    let Some(pd) = e.def().and_then(|d| d.param(id)) else { return Rect::NOTHING };
    let filmcraft_project::ParamKind::Float { min, max, soft_min, soft_max, decimals, .. } = pd.kind else { return Rect::NOTHING };
    let default = pd.default.as_f64().unwrap_or(0.0);
    let value = e.param(id).map(|p| p.f64_at(mt)).unwrap_or(default);
    let stops: Vec<DataColor> = match grad {
        Some(Ramp::Temp) => {
            (0..=24).map(|i| DataColor::new(lerp_col(Color32::from_rgb(70, 120, 230), Color32::from_rgb(240, 150, 50), i as f32 / 24.0))).collect()
        }
        Some(Ramp::Tint) => {
            (0..=24).map(|i| DataColor::new(lerp_col(Color32::from_rgb(60, 190, 80), Color32::from_rgb(220, 70, 200), i as f32 / 24.0))).collect()
        }
        Some(Ramp::Hue) => (0..=24)
            .map(|i| {
                let rgb = filmcraft_color::hsl_to_rgb(i as f32 / 24.0, 0.8, 0.5);
                DataColor::new(Color32::from_rgb((rgb[0] * 255.0) as u8, (rgb[1] * 255.0) as u8, (rgb[2] * 255.0) as u8))
            })
            .collect(),
        None => Vec::new(),
    };
    let Some(output) = Field::new(label.to_string())
        .show(ui, |ui, _| {
            let mut field = SliderField::new(label.to_string(), Bind::given(value).reset(default), soft_min..=soft_max)
                .layout(SliderFieldLayout::Inline)
                .numeric_range(min..=max)
                .typed_decimals(decimals as usize)
                // The value as text in the value colour with one decimal at the row's end, framed only while edited.
                .field_look(FieldLook::Inline)
                .field_decimals(FieldDecimals::Fixed(1))
                .field_sizing(Sizing::Content)
                .automation_key(format!("lumetri.param.{id}"));
            if !stops.is_empty() {
                field = field.track_face(TrackFace::new(ToneRamp::new(&stops)));
            }
            field.show(ui)
        })
        .inner
    else {
        return Rect::NOTHING;
    };
    let factor = 10f64.powi(decimals as i32);
    for event in &output.edit.events {
        let value = (event.value().copied().unwrap_or(value) * factor).round() / factor;
        let key = format!("param:{}:{idx}:{id}", clip.0);
        if let Err(err) = crate::value_edit::run(app, event, "effects.setParam", json!({"clip": clip.0, "effect": idx, "param": id, "value": value}), &key) {
            app.ui.status = err;
        }
    }
    output.edit.response.rect
}

fn lerp_col(a: Color32, b: Color32, f: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Edits the engine's normalised points in the graph's whole-level coordinates.
fn curve_graph(ui: &mut egui::Ui, app: &mut FilmcraftApp, e: &EffectInstance, curve: (&str, &str, bool), target: (ClipId, usize)) {
    use craft::imaging::ui::curve::{Curve, CurveChannel, CurveDomain, CurveGraph, CurvePlot, CurveSampler};
    use craft::imaging::ui::histogram::ChannelColor;
    use craft::ui::contract::{Bind, Props as _, Show as _};
    use craft::ui::style::DataChannel;

    const LEVELS: f32 = 1000.0;
    let (id, label, hue_family) = curve;
    let (clip, idx) = target;
    let mut points = e.param(id).and_then(|p| p.value.as_curve()).unwrap_or_default().to_vec();
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    // The graph works in whole levels; each stored point keeps its own coordinates while the graph leaves it alone.
    let shown: Vec<([f32; 2], [f32; 2])> = points.into_iter().map(|p| ([(p[0] * LEVELS).round(), (p[1] * LEVELS).round()], p)).collect();
    let curve = Curve::smooth(shown.iter().map(|(level, _)| *level).collect());
    let domain = if id.starts_with("hue_vs_") {
        CurveDomain::Hue
    } else if hue_family {
        CurveDomain::Free
    } else {
        CurveDomain::Tone
    };
    let color = ChannelColor::Channel(match id {
        "curve_red" => DataChannel::Red,
        "curve_green" => DataChannel::Green,
        "curve_blue" => DataChannel::Blue,
        _ => DataChannel::Luma,
    });
    let channels = [CurveChannel::new(label.to_string(), color)];
    let mut graph = CurveGraph::new(label.to_string(), Bind::given(curve.clone()))
        .channels(&channels)
        .levels(1000)
        .domain(domain)
        .plot(CurvePlot::Bare)
        .fill_width()
        .automation_key(format!("lumetri.curve.{id}"));
    if hue_family {
        let periodic = domain == CurveDomain::Hue;
        graph = graph.sampler(CurveSampler::new(move |points| {
            let points: Vec<_> = points.iter().map(|p| [p[0] / LEVELS, p[1] / LEVELS]).collect();
            let values = if periodic { filmcraft_render::effects::hue_lut(&points, 1001) } else { filmcraft_render::effects::vs_sat_lut(&points, 1001) };
            values.unwrap_or_else(|| vec![0.5; 1001]).into_iter().map(|v| v * LEVELS).collect()
        }));
    }
    // As wide as the panel, and as tall up to its size role's cap (`size.plot.grown`).
    let output = graph.show(ui);
    for event in &output.edit.events {
        let value = event.value().unwrap_or(&curve);
        let points: Vec<_> = value
            .points()
            .unwrap_or_default()
            .iter()
            .map(|p| shown.iter().find(|(level, _)| level == p).map_or([p[0] / LEVELS, p[1] / LEVELS], |(_, stored)| *stored))
            .collect();
        let key = format!("param:{}:{idx}:{id}", clip.0);
        if let Err(err) = crate::value_edit::run(app, event, "effects.setParam", json!({"clip": clip.0, "effect": idx, "param": id, "value": points}), &key) {
            app.ui.status = err;
        }
    }
}

/// Balance offset and lightness for one tonal range (automation id `lumetri.wheel.<param>`).
fn balance_wheel(ui: &mut egui::Ui, app: &mut FilmcraftApp, effect: (&EffectInstance, Tick), ids: (&str, &str, &str), target: (ClipId, usize)) {
    use craft::color_ui::ui::BalanceWheel;
    use craft::ui::contract::{Bind, Props as _, Show as _};

    let (e, mt) = effect;
    let (id, lid, label) = ids;
    let (clip, idx) = target;
    let offset = e.param(id).map(|p| p.vec2_at(mt)).unwrap_or_default();
    let offset = [offset.x, offset.y];
    let lightness = e.param(lid).map(|p| p.f64_at(mt)).unwrap_or(0.0);
    let output = BalanceWheel::new(label.to_string(), Bind::given(offset).reset([0.0, 0.0]))
        .lightness(Bind::given(lightness).reset(0.0), -100.0..=100.0)
        .automation_key(format!("lumetri.wheel.{id}"))
        .show(ui);
    for event in &output.offset.events {
        let value = event.value().copied().unwrap_or(offset);
        let key = format!("param:{}:{idx}:{id}", clip.0);
        if let Err(err) = crate::value_edit::run(app, event, "effects.setParam", json!({"clip": clip.0, "effect": idx, "param": id, "value": value}), &key) {
            app.ui.status = err;
        }
    }
    if let Some(edit) = output.lightness {
        for event in &edit.events {
            let value = event.value().copied().unwrap_or(lightness);
            let key = format!("param:{}:{idx}:{lid}", clip.0);
            if let Err(err) = crate::value_edit::run(app, event, "effects.setParam", json!({"clip": clip.0, "effect": idx, "param": lid, "value": value}), &key)
            {
                app.ui.status = err;
            }
        }
    }
}

/// Comparison and matching controls.
fn match_controls(ui: &mut egui::Ui, app: &mut FilmcraftApp, clip: ClipId) {
    use craft::timeline::timecode::TimeFormat;
    use craft::timeline::ui::TimecodeField;
    use craft::ui::buttons::{Button, ToggleButton};
    use craft::ui::choice::Checkbox;
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
    use craft::ui::form::Field;

    subheading(ui, tl!("Color Match"));
    let comparing = app.ui.program.display_mode() == Some(crate::state::DisplayMode::Comparison);
    if ToggleButton::new(tl!("Comparison View"), Bind::given(comparing)).automation_key("lumetri.match.comparisonView").show(ui).value().is_some() {
        // Comparison View on / off (a Program monitor display mode)
        let display = if comparing { "composite" } else { "comparison" };
        if let Some(Err(err)) = crate::panels::monitor_view::route(app, ui.ctx(), &format!("view.display.{display}"), &json!({"monitor": "program"})) {
            app.ui.status = err;
        }
    }
    // While comparing, the field shows and edits the Program monitor's comparison reference.
    let shown = app.ui.program.compare_ref.filter(|_| comparing).map(Tick).unwrap_or(app.ui.lumetri.match_reference);
    let mut reference = shown;
    let format = app.session.active_sequence().map(|q| TimeFormat::timecode(q.settings.frame_rate).drop_frame(q.settings.drop_frame)).unwrap_or_default();
    Field::new(tl!("Reference"))
        // A boxed field as wide as its timecode, as production's, not the row's width.
        .show(ui, |ui, _| {
            TimecodeField::new(tl!("Reference"), Bind::bound(&mut reference), format)
                .sizing(craft::ui::contract::Sizing::Content)
                .automation_key("lumetri.match.reference")
                .show(ui)
        });
    if !comparing {
        app.ui.lumetri.match_reference = reference;
    } else if reference != shown
        && let Some(Err(err)) = crate::panels::monitor_view::route(app, ui.ctx(), "compare.setReference", &json!({"time": reference.0}))
    {
        app.ui.status = err;
    }
    Checkbox::new(Bind::bound(&mut app.ui.lumetri.face_detection))
        .label(tl!("Face Detection (protect skin tones)"))
        .automation_key("lumetri.match.faceDetection")
        .show(ui);
    if Button::new(tl!("Apply Match")).automation_key("lumetri.match.apply").show(ui).clicked() {
        let params = json!({"referenceTime": reference.0, "faceDetection": app.ui.lumetri.face_detection, "clip": clip.0});
        if let Err(err) = app.session.execute("lumetri.applyMatch", params) {
            app.ui.status = err.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::host::{AppInfo, Host, PickKind, Picked, ScriptedFiles, Wake};
    use craft::platform::open::FileIntake;
    use filmcraft_color::{Lut, Lut3d};
    use std::sync::Arc;

    fn picker(files: ScriptedFiles) -> (FilmcraftApp, egui::Context, Arc<ScriptedFiles>, ClipId) {
        let files = Arc::new(files);
        let ctx = egui::Context::default();
        Host::builder(AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" }).files(files.clone()).install(&ctx);
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
        session.execute("lumetri.setLook", json!({"clip": clip.0, "lut": "builtin:look-monochrome"})).unwrap();
        (FilmcraftApp::new(session, &ctx), ctx, files, clip)
    }

    fn look(app: &FilmcraftApp, clip: ClipId) -> &ParamValue {
        let (_, item) = app.session.active_sequence().unwrap().find_item(clip).unwrap();
        &item.effects.iter().find(|e| e.effect == "lumetri").unwrap().param("look_lut").unwrap().value
    }

    #[test]
    fn lut_browse_imports_multiple_files_and_keeps_the_single_picker() {
        let _english = crate::i18n::English::hold();
        let temp = tempfile::tempdir().unwrap();
        let swap = temp.path().join("Swap.cube");
        let tint = temp.path().join("Tint.cube");
        std::fs::write(&swap, Lut::from_cube(Lut3d::from_fn(2, |c| [c[2], c[1], c[0]])).to_cube()).unwrap();
        std::fs::write(&tint, Lut::from_cube(Lut3d::from_fn(2, |c| [c[0], c[1] * 0.5, c[2]])).to_cube()).unwrap();
        let (mut app, ctx, files, clip) = picker(ScriptedFiles::held());
        let before = app.session.project.clone();
        browse_slot(&mut app, "lumetri.setLook", clip);
        app.poll_native_dialog(&ctx);
        assert_eq!(files.requests()[0].kind, PickKind::OpenMany);
        assert_eq!(files.requests()[0].filters[0].extensions, ["cube", "3dl"]);
        files.answer(Picked::Paths(vec![swap.clone(), tint.clone()])).unwrap();
        app.poll_native_dialog(&ctx);
        assert_eq!(app.session.project.luts.iter().map(|lut| lut.name.as_str()).collect::<Vec<_>>(), ["Swap", "Tint"]);
        assert_eq!(app.ui.status, "Imported 2 LUTs");
        assert_eq!(look(&app, clip), &ParamValue::Text("builtin:look-monochrome".into()));
        app.session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(app.session.project, before, "one undo removes the batch");

        browse_slot(&mut app, "lumetri.setLook", clip);
        app.poll_native_dialog(&ctx);
        files.answer(Picked::Paths(vec![swap.clone()])).unwrap();
        app.poll_native_dialog(&ctx);
        assert_eq!(look(&app, clip), &ParamValue::Text(format!("lib:{}", app.session.project.luts[0].id)));
        app.session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(app.session.project, before, "the import and the look are one undo step");

        browse_slot(&mut app, "lumetri.setLook", clip);
        app.poll_native_dialog(&ctx);
        app.session.execute("file.newProject", json!({"force": true})).unwrap();
        files.answer(Picked::Paths(vec![swap, tint])).unwrap();
        app.poll_native_dialog(&ctx);
        assert!(app.session.project.luts.is_empty(), "the answer belongs to the previous project");
    }

    #[test]
    fn delayed_browser_lut_browse_never_imports_media() {
        let (app, ctx, files, clip) = picker(ScriptedFiles::held().in_browser());
        let (intake, sender) = FileIntake::new(Wake::new(|| {}));
        let mut app = app.with_intake(sender);
        let swap = Lut::from_cube(Lut3d::from_fn(2, |c| [c[2], c[1], c[0]]));
        let tint = Lut::from_cube(Lut3d::from_fn(2, |c| [c[0], c[1] * 0.5, c[2]]));
        let before = app.session.project.clone();
        let sources = app.session.media.open_sources();
        let journal = app.session.journal.len();
        let frame = |app: &mut FilmcraftApp| {
            ctx.run_ui(egui::RawInput::default(), |ui| app.poll_native_dialog(ui.ctx())).textures_delta.clear();
        };
        let pick = |app: &mut FilmcraftApp, batch| {
            browse_slot(app, "lumetri.setLook", clip);
            frame(app);
            assert!(app.pending_pick());
            assert_eq!(app.session.project, before, "nothing imported before the answer");
            assert!(!files.requests().last().unwrap().by_reference, "the browser must return bytes to this picker");
            files.answer(Picked::Contents(batch)).unwrap();
            frame(app);
            assert!(!app.pending_pick());
            assert!(intake.take().is_empty(), "no files reached the browser media intake");
            assert!(app.session.journal[journal..].iter().all(|(id, _)| id != "file.import"));
            assert!(app.session.log.entries.iter().all(|entry| entry.source != "file.import"), "no failed media import either");
            assert!(app.session.project.items.keys().eq(before.items.keys()));
            for (id, item) in &before.items {
                if matches!(item.kind, filmcraft_project::ItemKind::Media(_)) {
                    assert_eq!(app.session.project.item(*id), Some(item));
                }
            }
            assert_eq!(app.session.media.open_sources(), sources);
        };
        pick(&mut app, vec![("Swap.3dl".into(), swap.to_3dl().unwrap().into_bytes()), ("Tint.3dl".into(), tint.to_3dl().unwrap().into_bytes())]);
        assert_eq!(app.session.project.items, before.items);
        assert_eq!(app.session.project.luts.iter().map(|lut| lut.name.as_str()).collect::<Vec<_>>(), ["Swap", "Tint"]);
        assert_eq!(look(&app, clip), &ParamValue::Text("builtin:look-monochrome".into()));
        app.session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(app.session.project, before);

        pick(&mut app, vec![("Swap.cube".into(), swap.to_cube().into_bytes())]);
        assert_eq!(app.session.project.luts.len(), 1);
        assert_eq!(look(&app, clip), &ParamValue::Text(format!("lib:{}", app.session.project.luts[0].id)));
        // The sequence itself is an item. Restore its look to check that nothing else in any item changed.
        app.session.execute("lumetri.setLook", json!({"clip": clip.0, "lut": "builtin:look-monochrome"})).unwrap();
        assert_eq!(app.session.project.items, before.items);
    }

    #[test]
    fn a_browser_lut_pick_is_one_undo_step_and_a_missing_clip_imports_nothing() {
        let (mut app, ctx, files, clip) = picker(ScriptedFiles::held().in_browser());
        let swap = Lut::from_cube(Lut3d::from_fn(2, |c| [c[2], c[1], c[0]]));
        let before = app.session.project.clone();
        let frame = |app: &mut FilmcraftApp| {
            ctx.run_ui(egui::RawInput::default(), |ui| app.poll_native_dialog(ui.ctx())).textures_delta.clear();
        };
        let open = |app: &mut FilmcraftApp| {
            browse_slot(app, "lumetri.setLook", clip);
            frame(app);
            assert!(app.pending_pick());
        };
        let answer = |app: &mut FilmcraftApp| {
            files.answer(Picked::Contents(vec![("Swap.cube".into(), swap.to_cube().into_bytes())])).unwrap();
            frame(app);
        };

        open(&mut app);
        answer(&mut app);
        assert_eq!(look(&app, clip), &ParamValue::Text(format!("lib:{}", app.session.project.luts[0].id)));
        app.session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(app.session.project, before, "the import and the look are one undo step");

        // The clip is deleted while the picker is open: the answer imports nothing.
        open(&mut app);
        app.session.execute("timeline.delete", json!({"clips": [clip.0]})).unwrap();
        let without_clip = app.session.project.clone();
        app.ui.status.clear();
        answer(&mut app);
        assert_eq!(app.session.project, without_clip, "a slot that is gone leaves the library as it was");
        assert!(!app.ui.status.is_empty(), "the refusal is shown");
    }
}
