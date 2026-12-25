//! Create Captions from Transcript (Premiere's Text panel ▸ Create captions dialog).
//!
//! `transcript.createCaptions` run without params from the UI (the Transcript toolbar, the
//! Captions tab, Sequence ▸ Transcript, `ui.menu.invoke`) opens this dialog instead; with params,
//! or from `engine.execute` (#1540), the engine command runs directly. The dialog opens with the
//! settings used last time (`Preferences::captions`), where Premiere goes back to its default
//! preset on every use.
//!
//! Hosted on the main window's [`craft::ui::shell::WindowDialogs`], so agents can inspect and edit
//! it with `ui.dialog.set` / `ui.dialog.confirm` / `ui.dialog.cancel` or drive its controls by
//! automation key: `captions.preset`, `captions.presetMenu`, `captions.savePreset`,
//! `captions.deletePreset`, `captions.presetName`, `captions.presetSave`, `captions.presetCancel`,
//! `captions.prefs` (the section toggle), `captions.format`, `captions.style`,
//! `captions.layout.single`, `captions.layout.double`, `captions.maxChars`, `captions.minSeconds`,
//! `captions.gapFrames`, `captions.wordsPerCaption`, `captions.create`, `captions.cancel`.

use std::sync::Arc;

use craft::behavior::IconId;
use craft::ui::buttons::Button;
use craft::ui::choice::{Radio, RadioGroup};
use craft::ui::contract::{Bind, Entry, FieldLayout, Gap, LeastWidth, PopupKind, Props as _, Show as _, ShowContainer as _, Sizing, Trigger};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, HeldAnswer, HeldOk, StackDialog, dialog_id};
use craft::ui::display::{Icon, Text};
use craft::ui::form::{Field, FieldDecimals, SliderField, SliderFieldLayout};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::menu::{Menu, MenuRow, menu_rows};
use craft::ui::pickers::Select;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::Label as UiLabel;
use craft::ui::sections::{DialogRole, FooterButton, Section};
use craft::ui::text::TextField;
use filmcraft_engine::transcript::{CaptionPreset, CaptionSettings, builtin_caption_presets};
use filmcraft_project::{CaptionFormat, CaptionStyle};
use serde_json::{Value, json};

use crate::FilmcraftApp;

const COMMAND: &str = "transcript.createCaptions";
const DIALOG_KEY: &str = "captions";
const DIALOG_WIDTH: u16 = 440;

#[derive(Clone, Debug, PartialEq)]
enum PresetPick {
    Builtin(String),
    User(String),
}

#[derive(Clone, Debug, PartialEq)]
enum StylePick {
    Default,
    Track(usize),
}

enum Request {
    SavePreset(String, CaptionSettings),
    DeletePreset(String),
}

/// Hosted Create Captions from Transcript dialog.
pub struct CaptionDialog {
    project: Arc<()>,
    settings: CaptionSettings,
    user_presets: Vec<CaptionPreset>,
    tracks: Vec<(String, CaptionStyle)>,
    collapsed: bool,
    saving: Option<String>,
    requests: Vec<Request>,
    held: HeldAnswer<()>,
}

fn sequence_tracks(app: &FilmcraftApp) -> Vec<(String, CaptionStyle)> {
    app.session
        .active_sequence()
        .map(|q| q.caption_tracks.iter().enumerate().map(|(i, tr)| (format!("C{} · {}", i + 1, tr.name), tr.style.clone())).collect())
        .unwrap_or_default()
}

/// `transcript.createCaptions` without params opens the dialog. Returns None for other ids.
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if id != COMMAND || !params.as_object().is_none_or(|m| m.is_empty()) {
        return None;
    }
    if let Err(e) = filmcraft_engine::find_command(id).map_or(Ok(()), |c| (c.enabled)(&app.session)) {
        app.ui.status = e.clone();
        return Some(Err(e));
    }
    let dialog = CaptionDialog {
        project: app.session.project_instance.clone(),
        settings: app.session.prefs.captions.last.clone(),
        user_presets: app.session.prefs.captions.user_presets.clone(),
        tracks: sequence_tracks(app),
        collapsed: false,
        saving: None,
        requests: Vec::new(),
        held: HeldAnswer::new(),
    };
    super::dialogs::host(ctx).with(|host| host.open(dialog));
    Some(Ok(json!({"dialog": DIALOG_KEY})))
}

/// The preset the settings match: a saved preset exactly, a built-in one whatever the style
/// (built-in presets leave the style alone). None = Custom.
fn matching_preset(s: &CaptionSettings, user: &[CaptionPreset]) -> Option<(String, bool)> {
    if let Some(p) = user.iter().find(|p| p.settings == *s) {
        return Some((p.name.clone(), true));
    }
    builtin_caption_presets()
        .into_iter()
        .find(|p| CaptionSettings { style: s.style.clone(), style_name: s.style_name.clone(), ..p.settings.clone() } == *s)
        .map(|p| (p.name, false))
}

/// Apply a preset: built-in presets keep the chosen style.
fn apply_preset(s: &mut CaptionSettings, p: &CaptionPreset, builtin: bool) {
    let (style, name) = (s.style.clone(), s.style_name.clone());
    *s = p.settings.clone();
    if builtin {
        s.style = style;
        s.style_name = name;
    }
}

fn save_prefs(app: &mut FilmcraftApp, f: impl FnOnce(&mut filmcraft_engine::transcript::CaptionPrefs)) {
    let mut p = app.session.prefs.clone();
    f(&mut p.captions);
    if p != app.session.prefs
        && let Err(e) = app.session.set_prefs(p)
    {
        app.ui.status = tlf!("Couldn't save caption settings: {e}", e = e.to_string());
    }
}

fn label_with_help(ui: &mut egui::Ui, label: &str, help: &str) {
    Row::new().fill_width().show(ui, |ui, _| {
        Text::new(label.to_owned()).show(ui);
        if !help.is_empty() {
            Icon::new(IconSpec::svg(IconId::new("info"))).label(help.to_owned()).tooltip(help.to_owned()).show(ui);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn slider_row(ui: &mut egui::Ui, id: &str, label: &str, help: &str, v: &mut f64, range: std::ops::RangeInclusive<f64>, decimals: usize, unit: &str) -> bool {
    let before = *v;
    label_with_help(ui, label, help);
    let step = if decimals == 0 { 1.0 } else { 0.1 };
    let out = SliderField::new(label.to_owned(), Bind::bound(v), range)
        .step(step)
        .unit(unit.to_owned())
        .layout(SliderFieldLayout::Inline)
        .field_decimals(FieldDecimals::Fixed(decimals))
        .automation_key(id)
        .show(ui);
    !out.edit.events.is_empty() || (*v - before).abs() > f64::EPSILON
}

impl StackDialog for CaptionDialog {
    type Result = ();

    fn id(&self) -> DialogId {
        dialog_id(DIALOG_KEY)
    }

    fn key(&self) -> Option<&str> {
        Some(DIALOG_KEY)
    }

    fn held_state(&self) -> Option<HeldOk> {
        self.held.state()
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<Self::Result> {
        if let Some(done) = self.held.finish() {
            return Some(done);
        }
        if !self.held.is_waiting() {
            self.held.file(());
        }
        None
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({
            "format": self.settings.format,
            "lines": self.settings.lines,
            "maxChars": self.settings.max_chars,
            "minSeconds": self.settings.min_seconds,
            "gapFrames": self.settings.gap_frames,
            "wordsPerCaption": self.settings.words_per_caption,
            "styleName": self.settings.style_name,
            "preset": matching_preset(&self.settings, &self.user_presets).map(|(n, _)| n),
            "collapsed": self.collapsed,
            "saving": self.saving,
        }))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        let mut changed = true;
        match field {
            "format" => {
                let raw = value.as_str().ok_or_else(|| format!("`{field}` requires a string"))?;
                let fmt = CaptionFormat::from_name(raw).ok_or_else(|| format!("unknown caption format `{raw}`"))?;
                self.settings.format = fmt.label().into();
                if let Some(cols) = fmt.max_columns() {
                    self.settings.max_chars = self.settings.max_chars.min(cols as u32);
                }
            }
            "lines" => {
                let n = value.as_u64().ok_or_else(|| format!("`{field}` requires 1 or 2"))?;
                if !matches!(n, 1 | 2) {
                    return Err(format!("`{field}` must be 1 or 2"));
                }
                self.settings.lines = n as u32;
            }
            "maxChars" => {
                let n = value.as_u64().ok_or_else(|| format!("`{field}` requires a positive integer"))?;
                let max_cols = CaptionFormat::from_name(&self.settings.format).unwrap_or_default().max_columns().unwrap_or(80) as u64;
                self.settings.max_chars = n.clamp(1, max_cols) as u32;
            }
            "minSeconds" => {
                let v = value.as_f64().filter(|x| x.is_finite()).ok_or_else(|| format!("`{field}` requires a number"))?;
                self.settings.min_seconds = (v * 10.0).round().clamp(0.0, 100.0) / 10.0;
            }
            "gapFrames" => {
                let n = value.as_u64().ok_or_else(|| format!("`{field}` requires a non-negative integer"))?;
                self.settings.gap_frames = n.min(1000) as u32;
            }
            "wordsPerCaption" => {
                let n = value.as_u64().ok_or_else(|| format!("`{field}` requires a non-negative integer"))?;
                self.settings.words_per_caption = n.min(1000) as u32;
            }
            "preset" => {
                let name = value.as_str().ok_or_else(|| format!("`{field}` requires a string"))?;
                if let Some(p) = self.user_presets.iter().find(|p| p.name == name).cloned() {
                    apply_preset(&mut self.settings, &p, false);
                } else if let Some(p) = builtin_caption_presets().into_iter().find(|p| p.name == name) {
                    apply_preset(&mut self.settings, &p, true);
                } else {
                    return Err(format!("unknown caption preset `{name}`"));
                }
            }
            "collapsed" => {
                self.collapsed = value.as_bool().ok_or_else(|| format!("`{field}` requires a boolean"))?;
                changed = false;
            }
            "saving" => {
                self.saving =
                    if value.is_null() { None } else { Some(value.as_str().ok_or_else(|| format!("`{field}` requires a string or null"))?.to_owned()) };
                changed = false;
            }
            _ => return Err(format!("unknown field `{field}`")),
        }
        if changed {
            self.held.clear_refusal();
        }
        Ok(())
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        if let Some(done) = self.held.finish() {
            return Some(DialogResult::Ok(done));
        }
        let reason = self.held.refusal().map(|(reason, _)| reason.clone());
        let buttons = [
            FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("cancel"),
            FooterButton::new(tl!("Create captions"), DialogRole::Accept).key("create").enabled(!self.held.is_waiting()).stays_open(true),
        ];
        let mut edited = false;
        let dialog = Dialog::new(tl!("Create captions"))
            .automation_key(DIALOG_KEY)
            .least_width(LeastWidth::Points(DIALOG_WIDTH))
            .buttons(buttons)
            .refusal(move || reason.clone());
        let shown = dialog.show(ui, |ui, _| {
            Stack::new().fill_width().gap(Gap::Section).show(ui, |ui, _| {
                let s = &mut self.settings;

                // ---- Caption preset
                let matched = matching_preset(s, &self.user_presets);
                let current_preset =
                    matched.as_ref().map(|(name, user)| if *user { PresetPick::User(name.clone()) } else { PresetPick::Builtin(name.clone()) });
                let mut preset_entries: Vec<Entry<Option<PresetPick>>> = builtin_caption_presets()
                    .into_iter()
                    .map(|p| Entry::new(Some(PresetPick::Builtin(p.name.clone())), crate::i18n::t(&p.name).to_string()))
                    .collect();
                if !self.user_presets.is_empty() {
                    preset_entries.push(Entry::separator());
                    preset_entries.extend(self.user_presets.iter().map(|p| Entry::new(Some(PresetPick::User(p.name.clone())), p.name.clone())));
                }
                Field::new(tl!("Caption preset")).layout(FieldLayout::Above).show(ui, |ui, _| {
                    Row::new().fill_width().show(ui, |ui, _| {
                        let picked = Select::new(tl!("Caption preset"), Bind::given(current_preset.clone()), &preset_entries)
                            .placeholder(tl!("Custom"))
                            .sizing(Sizing::FillWidth)
                            .automation_key("captions.preset")
                            .show(ui)
                            .value()
                            .cloned()
                            .flatten();
                        if let Some(pick) = picked {
                            match pick {
                                PresetPick::Builtin(name) => {
                                    if let Some(p) = builtin_caption_presets().into_iter().find(|p| p.name == name) {
                                        apply_preset(s, &p, true);
                                        edited = true;
                                    }
                                }
                                PresetPick::User(name) => {
                                    if let Some(p) = self.user_presets.iter().find(|p| p.name == name) {
                                        apply_preset(s, p, false);
                                        edited = true;
                                    }
                                }
                            }
                        }
                        let opener = Button::new("•••").popup(PopupKind::Menu).automation_key("captions.presetMenu").show(ui);
                        let saved = matched.as_ref().filter(|(_, u)| *u).map(|(n, _)| n.clone());
                        let rows = [
                            MenuRow::Entry(Entry::new("save", tl!("Save as preset…")).full_key("captions.savePreset")),
                            MenuRow::Entry(Entry::new("delete", tl!("Delete preset")).enabled(saved.is_some()).full_key("captions.deletePreset")),
                        ];
                        let choice = Menu::new(tl!("Caption preset")).opened_by(&opener.response, Trigger::Click).show(ui, |ui, _| menu_rows(ui, &rows));
                        match choice.inner.flatten() {
                            Some("save") => {
                                self.saving = Some(saved.unwrap_or_default());
                            }
                            Some("delete") => {
                                if let Some(name) = saved {
                                    self.requests.push(Request::DeletePreset(name));
                                }
                            }
                            _ => {}
                        }
                    });
                });
                if let Some(name) = self.saving.as_mut() {
                    let mut save_as: Option<String> = None;
                    let mut cancel_save = false;
                    Row::new().fill_width().show(ui, |ui, _| {
                        let out = TextField::new(tl!("Preset name"), Bind::bound(name))
                            .placeholder(tl!("Preset name"))
                            .submits()
                            .sizing(Sizing::FillWidth)
                            .automation_key("captions.presetName")
                            .show(ui);
                        let trimmed = name.trim();
                        if out.events.committed().is_some() && !trimmed.is_empty() {
                            save_as = Some(trimmed.to_string());
                        }
                        if Button::new(tl!("Save")).enabled(!trimmed.is_empty()).automation_key("captions.presetSave").show(ui).clicked() && !trimmed.is_empty()
                        {
                            save_as = Some(trimmed.to_string());
                        }
                        if Button::new(tl!("Cancel")).automation_key("captions.presetCancel").show(ui).clicked() {
                            cancel_save = true;
                        }
                    });
                    if let Some(name) = save_as {
                        self.requests.push(Request::SavePreset(name, s.clone()));
                        self.saving = None;
                    } else if cancel_save {
                        self.saving = None;
                    }
                }

                // ---- Captioning Preferences
                let mut open = !self.collapsed;
                Section::new(tl!("Captioning Preferences (format, max/min length, lines)"))
                    .quiet_header()
                    .open(Bind::bound(&mut open))
                    .automation_key("captions.prefs")
                    .show(ui, |ui, _| {
                        Stack::new().fill_width().gap(Gap::Section).show(ui, |ui, _| {
                            // Format
                            let fmt = CaptionFormat::from_name(&s.format).unwrap_or_default();
                            let fmt_entries: Vec<Entry<CaptionFormat>> =
                                CaptionFormat::ALL.into_iter().map(|f| Entry::new(f, crate::i18n::t(f.label()).to_string())).collect();
                            Field::new(tl!("Format")).layout(FieldLayout::Above).show(ui, |ui, _| {
                                if let Some(&picked) = Select::new(tl!("Format"), Bind::given(fmt), &fmt_entries)
                                    .sizing(Sizing::FillWidth)
                                    .automation_key("captions.format")
                                    .show(ui)
                                    .value()
                                {
                                    s.format = picked.label().into();
                                    if let Some(cols) = picked.max_columns() {
                                        s.max_chars = s.max_chars.min(cols as u32);
                                    }
                                    edited = true;
                                }
                            });

                            // Style
                            label_with_help(
                                ui,
                                tl!("Style"),
                                tl!("The caption track style of the new track: the default style, or the style of a caption track in this sequence."),
                            );
                            let current_style = match &s.style {
                                None => Some(StylePick::Default),
                                Some(st) => self.tracks.iter().position(|(_, tr)| tr == st).map(StylePick::Track),
                            };
                            let style_placeholder = if s.style_name.is_empty() { tl!("Custom").to_string() } else { s.style_name.clone() };
                            let mut style_entries = vec![Entry::new(Some(StylePick::Default), tl!("Default").to_string())];
                            style_entries.extend(self.tracks.iter().enumerate().map(|(i, (name, _))| Entry::new(Some(StylePick::Track(i)), name.clone())));
                            if let Some(Some(pick)) = Select::new(tl!("Style"), Bind::given(current_style), &style_entries)
                                .placeholder(style_placeholder)
                                .sizing(Sizing::FillWidth)
                                .automation_key("captions.style")
                                .show(ui)
                                .value()
                                .cloned()
                            {
                                match pick {
                                    StylePick::Default => {
                                        s.style = None;
                                        s.style_name.clear();
                                    }
                                    StylePick::Track(i) => {
                                        if let Some((name, style)) = self.tracks.get(i) {
                                            s.style = Some(style.clone());
                                            // "C2 · TEXS.ORG" → "TEXS.ORG": track numbers change between sequences
                                            s.style_name = name.split_once(" · ").map_or(name.as_str(), |(_, n)| n).to_string();
                                        }
                                    }
                                }
                                edited = true;
                            }

                            // Layout
                            Field::new(tl!("Layout")).layout(FieldLayout::Above).show(ui, |ui, _| {
                                let before = s.lines;
                                RadioGroup::new(tl!("Layout"), Bind::bound(&mut s.lines)).show(ui, |ui, _| {
                                    Row::new().show(ui, |ui, _| {
                                        Radio::new(1u32).label(tl!("Single Line")).automation_key("captions.layout.single").show(ui);
                                        Radio::new(2u32).label(tl!("Double Line")).automation_key("captions.layout.double").show(ui);
                                    });
                                });
                                if s.lines != before {
                                    edited = true;
                                }
                            });

                            // Sliders
                            let max_cols = CaptionFormat::from_name(&s.format).unwrap_or_default().max_columns().unwrap_or(80) as f64;
                            let mut v = f64::from(s.max_chars);
                            if slider_row(
                                ui,
                                "captions.maxChars",
                                tl!("Maximum length in characters"),
                                tl!("Words wrap to a new line, or a new caption, at this many characters."),
                                &mut v,
                                1.0..=max_cols,
                                0,
                                tl!("characters"),
                            ) {
                                s.max_chars = v.round().clamp(1.0, max_cols) as u32;
                                edited = true;
                            }
                            let mut v = s.min_seconds;
                            if slider_row(
                                ui,
                                "captions.minSeconds",
                                tl!("Minimum duration in seconds"),
                                tl!("A shorter caption is held into the silence after it, never over the next caption."),
                                &mut v,
                                0.0..=10.0,
                                1,
                                tl!("seconds"),
                            ) {
                                s.min_seconds = (v * 10.0).round().clamp(0.0, 100.0) / 10.0;
                                edited = true;
                            }
                            let mut v = f64::from(s.gap_frames);
                            if slider_row(
                                ui,
                                "captions.gapFrames",
                                tl!("Gap between captions (frames)"),
                                tl!("Frames left empty between one caption and the next."),
                                &mut v,
                                0.0..=30.0,
                                0,
                                tl!("frames"),
                            ) {
                                s.gap_frames = v.round().clamp(0.0, 1000.0) as u32;
                                edited = true;
                            }
                            let mut v = f64::from(s.words_per_caption);
                            let unit = if s.words_per_caption == 0 { tl!("words (no limit)") } else { tl!("words") };
                            if slider_row(
                                ui,
                                "captions.wordsPerCaption",
                                tl!("Maximum words per caption"),
                                tl!("0 = no limit. 1 makes word-by-word captions; with a minimum duration of 0, each word keeps its own timing."),
                                &mut v,
                                0.0..=20.0,
                                0,
                                unit,
                            ) {
                                s.words_per_caption = v.round().clamp(0.0, 1000.0) as u32;
                                edited = true;
                            }
                        });
                    });
                self.collapsed = !open;
            });
        });
        if edited {
            self.held.clear_refusal();
        }
        if shown.output.picked == Some(1) && !self.held.is_waiting() {
            self.held.file(());
        }
        shown.output.result(|| ())
    }
}

/// Every frame: apply preset save/delete requests and handle Create captions.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::dialogs::host(ctx);
    let stale = host.with(|h| h.get::<CaptionDialog>().filter(|d| !Arc::ptr_eq(&d.project, &app.session.project_instance)).map(StackDialog::id));
    if let Some(id) = stale {
        host.with(|h| h.cancel_by_id(ctx, id));
        return;
    }
    let requests = host.with(|h| h.get_mut::<CaptionDialog>().map(|d| std::mem::take(&mut d.requests)).unwrap_or_default());
    if !requests.is_empty() {
        for req in requests {
            match req {
                Request::SavePreset(name, settings) => {
                    save_prefs(app, |c| match c.user_presets.iter_mut().find(|p| p.name == name) {
                        Some(p) => p.settings = settings,
                        None => c.user_presets.push(CaptionPreset { name, settings }),
                    });
                }
                Request::DeletePreset(name) => {
                    save_prefs(app, |c| c.user_presets.retain(|p| p.name != name));
                }
            }
        }
        let user_presets = app.session.prefs.captions.user_presets.clone();
        host.with(|h| {
            if let Some(d) = h.get_mut::<CaptionDialog>() {
                d.user_presets = user_presets;
            }
        });
    }
    let create = host.with(|h| h.get_mut::<CaptionDialog>().and_then(|d| d.held.take().map(|()| d.settings.clone())));
    let Some(settings) = create else { return };
    let result = match app.session.execute(COMMAND, settings.params()) {
        Ok(r) => {
            let n = r["captions"].as_u64().unwrap_or(0);
            app.ui.status = tlf!("Created {n} captions", n = n);
            // after the status, so a save error replaces it instead of being covered by it
            save_prefs(app, |c| c.last = settings);
            app.ui.text_tab = "Captions".into();
            Ok(())
        }
        Err(e) => Err(UiLabel::from(e.to_string())),
    };
    host.with(|h| {
        if let Some(d) = h.get_mut::<CaptionDialog>() {
            d.held.answer(result);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_match_whatever_the_style() {
        let mut s = builtin_caption_presets()[2].settings.clone();
        s.style = Some(CaptionStyle::default());
        s.style_name = "TEXS.ORG".into();
        assert_eq!(matching_preset(&s, &[]), Some(("Word by Word".into(), false)));
        s.max_chars = 7;
        assert_eq!(matching_preset(&s, &[]), None);
        let user = vec![CaptionPreset { name: "Mine".into(), settings: s.clone() }];
        assert_eq!(matching_preset(&s, &user), Some(("Mine".into(), true)));
    }

    #[test]
    fn applying_a_builtin_preset_keeps_the_style() {
        let mut s = CaptionSettings { style: Some(CaptionStyle::default()), style_name: "TEXS.ORG".into(), max_chars: 7, ..Default::default() };
        let presets = builtin_caption_presets();
        apply_preset(&mut s, &presets[0], true);
        assert_eq!(s.max_chars, presets[0].settings.max_chars);
        assert_eq!(s.style_name, "TEXS.ORG");
        assert!(s.style.is_some());
    }
}
