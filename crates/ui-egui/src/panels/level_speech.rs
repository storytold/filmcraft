//! Level Speech… (Clip ▸ Audio Options): a hosted form around `clip.levelSpeech`. It opens with a
//! dry run of the selected clips, lists what each clip would get (or why it is left alone), measures
//! again when a value or the project changes, closes when another sequence or project is opened, and OK runs the
//! command for exactly the clips it opened for.
//!
//! Above its values the dialog has a presets row: the built-in targets and the presets the user saved, which
//! `clip.levelSpeech.presets`, `.savePreset` and `.deletePreset` list and store in the preferences. A pick sets the
//! values (`ui.dialog.set {field: "preset", value: <name>}`).
//!
//! Automation ids: `levelSpeech.count`, `levelSpeech.measuredAs`, `levelSpeech.target`, `levelSpeech.strength`,
//! `levelSpeech.replaceKeyframes`, `levelSpeech.summary`, `levelSpeech.clip.<id>` (a clip to change),
//! `levelSpeech.skipped.<id>` (a clip left alone), `levelSpeech.ok`, `levelSpeech.cancel`.

use std::sync::{Arc, Mutex, PoisonError};

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::patterns::presets::{NamedPresetEvent, PresetRow};
use craft::ui::runtime::memory::{Lifetime, SaveKey};
use filmcraft_engine::level_speech::STILL_LOADING;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, ActionDone, FormOwner};
use crate::FilmcraftApp;

const CMD: &str = "clip.levelSpeech";
const PRESETS_CMD: &str = "clip.levelSpeech.presets";
const SAVE_PRESET_CMD: &str = "clip.levelSpeech.savePreset";
const DELETE_PRESET_CMD: &str = "clip.levelSpeech.deletePreset";
/// The most rows one section lists; the rest are counted in one line.
const MAX_ROWS: usize = 200;

/// The values a list was made from: target, strength, replace keyframes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Values {
    target: f64,
    strength: f64,
    replace: bool,
}

/// One clip of the list.
struct Row {
    clip: u64,
    /// `{track} {start} {name}`.
    label: String,
    text: String,
    /// Left alone.
    skipped: bool,
}

/// The planned change of every clip, from a dry run.
#[derive(Default)]
struct Plan {
    rows: Vec<Row>,
    summary: String,
    /// How the clips are read, in words: it goes by the Mix of the sequence.
    reading: String,
    changed: usize,
    /// The fields hold a strength the list is not of yet: it is made once the value rests.
    measuring: bool,
    /// The sound of a clip was still loading (the web build): the list is asked for again after [`LOADING_REST_S`].
    loading: bool,
    /// The rows of the dry run the list was made from, as the command answered them: OK gives them to the run that
    /// writes (`expect`), which writes nothing when its own rows are other ones.
    listed: Value,
}

/// How long (seconds) a new strength rests before the list is made for it: the clips are listened to again with their
/// new curve while the window waits, which is too much for every step of a value being stepped, dragged or typed.
const STRENGTH_REST_S: f64 = 0.3;

/// How long (seconds) the list waits before it is asked for again while the sound of a clip is still loading.
const LOADING_REST_S: f64 = 0.5;

impl Plan {
    /// A dry run of `clip.levelSpeech` for `clips` with `values`.
    fn make(app: &mut FilmcraftApp, clips: &[u64], values: Values) -> Self {
        let params = json!({"clips": clips, "target": values.target, "strength": values.strength, "replaceKeyframes": values.replace, "dryRun": true});
        match app.session.execute(CMD, params) {
            Ok(listed) => Self::from_result(app, &listed),
            Err(error) => Self::refused(error.to_string()),
        }
    }

    /// No list, and why.
    fn refused(summary: String) -> Self {
        let loading = summary == STILL_LOADING;
        Self { summary, loading, ..Self::default() }
    }

    fn from_result(app: &FilmcraftApp, listed: &Value) -> Self {
        // the clip's start as the timeline writes time; seconds when there is no sequence to ask
        let settings = app.session.active_sequence().map(|q| (q.settings.frame_rate, q.settings.drop_frame));
        let at = |ticks: i64| {
            let t = filmcraft_time::Tick(ticks);
            match settings {
                Some((rate, drop)) => filmcraft_time::format_time(t, rate, drop, filmcraft_time::TimeDisplay::Timecode, 48000),
                None => format!("{:.1} s", t.seconds()),
            }
        };
        let num = |row: &Value, key: &str| row[key].as_f64().unwrap_or_default();
        let rows: Vec<Row> = listed["clips"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let start = at(row["start"].as_i64().unwrap_or_default());
                let label = format!("{} {start} {}", row["track"].as_str().unwrap_or_default(), row["name"].as_str().unwrap_or_default());
                let gain = format!("{:.2}", num(row, "gainDb"));
                match row["skipped"].as_str() {
                    Some("no change needed") => Row {
                        clip: row["clip"].as_u64().unwrap_or_default(),
                        label,
                        text: tlf!("{a} LUFS, gain {g} dB, no change needed", a = format!("{:.1}", num(row, "measuredLufs")), g = gain),
                        skipped: true,
                    },
                    // the engine's reason, looked up with the English text as the key
                    Some(reason) => Row {
                        clip: row["clip"].as_u64().unwrap_or_default(),
                        label,
                        text: crate::i18n::I18N.t(crate::i18n::lang(), reason).to_owned(),
                        skipped: true,
                    },
                    None => {
                        let mut text = tlf!(
                            "{a} → {b} LUFS, gain {g} dB",
                            a = format!("{:.1}", num(row, "measuredLufs")),
                            b = format!("{:.1}", num(row, "resultLufs")),
                            g = gain
                        );
                        let points = row["keyframes"].as_array().map_or(0, Vec::len);
                        if points > 0 {
                            text.push_str(&tlf!(", {k} level points", k = points));
                        }
                        match row["limitedBy"].as_str() {
                            Some("peak") => text.push_str(tl!(", limited by its peak")),
                            Some("boost") => text.push_str(tl!(", limited to +20 dB")),
                            _ => {}
                        }
                        Row { clip: row["clip"].as_u64().unwrap_or_default(), label, text, skipped: false }
                    }
                }
            })
            .collect();
        let changed = rows.iter().filter(|r| !r.skipped).count();
        let summary = tlf!("{n} to change, {m} left alone", n = changed, m = rows.len() - changed);
        let reading = match listed["measuredAs"].as_str() {
            Some("mono") => tl!("Mono sequence: each clip is read as one channel.").to_string(),
            _ => tl!("Stereo sequence: each clip is read as the stereo mix plays it.").to_string(),
        };
        Self { rows, summary, reading, changed, measuring: false, loading: false, listed: listed["clips"].clone() }
    }
}

/// The presets for the dialog's presets row, from `clip.levelSpeech.presets`: the rows, the values each sets (a
/// built-in preset the target only, one of the user all three) and the names of the built-in ones.
fn preset_lists(app: &mut FilmcraftApp) -> (Vec<PresetRow<String>>, Vec<(String, DialogFields)>, Vec<String>) {
    let listed = app.session.execute(PRESETS_CMD, json!({})).unwrap_or_default();
    let (mut rows, mut values, mut built_in) = (Vec::new(), Vec::new(), Vec::new());
    for preset in listed["presets"].as_array().into_iter().flatten() {
        let (Some(name), Some(target)) = (preset["name"].as_str(), preset["target"].as_f64()) else { continue };
        let mut fields = DialogFields::new();
        fields.set("target", target);
        if preset["builtIn"] == true {
            built_in.push(name.to_owned());
            // a built-in name is looked up with the English text as the key
            rows.push(PresetRow::item(name.to_owned(), crate::i18n::I18N.t(crate::i18n::lang(), name), 0));
        } else {
            fields.set("strength", preset["strength"].as_f64().unwrap_or_default());
            fields.set("replaceKeyframes", preset["replaceKeyframes"].as_bool().unwrap_or_default());
            rows.push(PresetRow::item(name.to_owned(), name, 0));
        }
        values.push((name.to_owned(), fields));
    }
    (rows, values, built_in)
}

/// The rows of one section, at most [`MAX_ROWS`], then a line that counts the rest.
fn section(out: &mut Vec<Param>, title: String, key: &str, rows: &[&Row]) {
    if rows.is_empty() {
        return;
    }
    out.push(Param::section(title));
    out.extend(rows.iter().take(MAX_ROWS).map(|row| Param::read_only_text(format!("{key}.{}", row.clip), row.label.clone(), row.text.clone())));
    if rows.len() > MAX_ROWS {
        out.push(Param::content_line(format!("{key}.more"), tlf!("and {n} more", n = rows.len() - MAX_ROWS)).full_width());
    }
}

struct LevelSpeechForm {
    /// The clips the dialog opened for.
    clips: Vec<u64>,
    /// The document those clips are of: another project opened meanwhile closes the dialog.
    epoch: u64,
    /// The sequence those clips are in: another sequence opened meanwhile (by automation) closes the dialog too.
    sequence: Option<filmcraft_engine::project::ItemId>,
    /// The values the list was made from.
    made_from: Values,
    /// The project the list was made of: an edit made while the dialog is open (by automation) makes the list again,
    /// so OK never writes for clips that changed since the list was made.
    made_of: std::sync::Weak<filmcraft_engine::project::Project>,
    /// Whether the list was made with proxies on: a clip with a proxy then plays (and is read) from it.
    made_with_proxies: bool,
    /// A strength that waits to be measured, and the time it was first seen.
    waiting: Option<(f64, f64)>,
    /// When a list whose sound is still loading is asked for again.
    again_at: Option<f64>,
    plan: Arc<Mutex<Plan>>,
}

impl LevelSpeechForm {
    fn values(&self, fields: &DialogFields) -> Values {
        Values {
            target: fields.number("target").unwrap_or(self.made_from.target),
            strength: fields.number("strength").unwrap_or(self.made_from.strength),
            replace: fields.bool("replaceKeyframes").unwrap_or(self.made_from.replace),
        }
    }

    /// Show `plan`, made just now from `values`.
    fn show(&mut self, app: &FilmcraftApp, values: Values, plan: Plan) {
        *self.plan.lock().unwrap_or_else(PoisonError::into_inner) = plan;
        self.made_from = values;
        self.made_of = Arc::downgrade(&app.session.project);
        self.made_with_proxies = app.session.media.use_proxies();
        self.waiting = None;
        self.again_at = None;
    }
}

/// Carries out what the presets row asked for with the engine's preset commands: New… keeps `values` under the name,
/// Rename… keeps the preset's own values under the new name, Delete removes it.
fn store_preset(app: &mut FilmcraftApp, event: NamedPresetEvent<String>, values: Values) -> Result<(), String> {
    let run = |app: &mut FilmcraftApp, command: &str, params: Value| app.session.execute(command, params).map(|_| ()).map_err(|error| error.to_string());
    match event {
        NamedPresetEvent::Create { name, .. } => {
            run(app, SAVE_PRESET_CMD, json!({"name": name, "target": values.target, "strength": values.strength, "replaceKeyframes": values.replace}))
        }
        NamedPresetEvent::Rename { key, text, .. } => {
            let listed = app.session.execute(PRESETS_CMD, json!({})).map_err(|error| error.to_string())?;
            let old = listed["presets"].as_array().into_iter().flatten().find(|preset| preset["name"] == key.as_str()).cloned();
            let old = old.ok_or_else(|| tlf!("No preset \"{name}\"", name = key))?;
            // one write: a full list is renamed too, and a refused write leaves both names as they were
            run(
                app,
                SAVE_PRESET_CMD,
                json!({"name": text, "replaces": key, "target": old["target"], "strength": old["strength"], "replaceKeyframes": old["replaceKeyframes"]}),
            )
        }
        NamedPresetEvent::Delete(name) => run(app, DELETE_PRESET_CMD, json!({"name": name})),
        _ => Ok(()),
    }
}

impl FormOwner for LevelSpeechForm {
    fn each_pass(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, form: &mut HostedParamDialog) -> ActionDone {
        if app.session.document_epoch != self.epoch || app.session.state.active_sequence != self.sequence {
            return ActionDone::Close;
        }
        let values = self.values(form.fields());
        let events = form.take_preset_events();
        if !events.is_empty() {
            for event in events {
                if let Err(error) = store_preset(app, event, values) {
                    app.ui.status = error;
                }
            }
            let (rows, presets, built_in) = preset_lists(app);
            form.set_presets(rows, presets, built_in);
        }
        let same_input = std::ptr::eq(self.made_of.as_ptr(), Arc::as_ptr(&app.session.project))
            && self.made_of.strong_count() > 0
            && self.made_with_proxies == app.session.media.use_proxies();
        if values == self.made_from && same_input {
            // back at the values the list is of
            self.waiting = None;
            let loading = {
                let mut plan = self.plan.lock().unwrap_or_else(PoisonError::into_inner);
                plan.measuring = false;
                plan.loading
            };
            if !loading {
                return ActionDone::Stay;
            }
            // the sound of a clip was not there yet: ask again from time to time
            let now = ctx.input(|i| i.time);
            let at = *self.again_at.get_or_insert(now + LOADING_REST_S);
            if now < at {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(at - now));
                return ActionDone::Stay;
            }
        }
        // a new target or check box is answered from what was heard; a new strength is listened to, once it rests
        if values.strength != self.made_from.strength {
            let (now, held) = ctx.input(|i| (i.time, i.pointer.any_down()));
            let rested = match self.waiting {
                Some((strength, since)) if strength == values.strength => !held && now - since >= STRENGTH_REST_S,
                _ => {
                    self.waiting = Some((values.strength, now));
                    false
                }
            };
            if !rested {
                self.plan.lock().unwrap_or_else(PoisonError::into_inner).measuring = true;
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(STRENGTH_REST_S));
                return ActionDone::Stay;
            }
        }
        let plan = Plan::make(app, &self.clips, values);
        self.show(app, values, plan);
        ActionDone::Stay
    }

    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let v = self.values(&result.fields);
        // the list can be of audio that no longer plays with nothing in the project changed (a proxy that could not be
        // opened opens now, a file changed on disk): the run is given the rows the list shows and writes only those, in
        // the same call that measures, else it is refused, and the dialog lists again and waits
        let listed = self.plan.lock().unwrap_or_else(PoisonError::into_inner).listed.clone();
        let mut params = json!({"clips": self.clips, "target": v.target, "strength": v.strength, "replaceKeyframes": v.replace});
        if !listed.is_null() {
            params["expect"] = listed.clone();
        }
        match app.session.execute(CMD, params) {
            Ok(done) => {
                let n = done["changed"].as_u64().unwrap_or_default();
                let m = done["clips"].as_array().map_or(0, Vec::len).saturating_sub(n as usize);
                app.ui.status =
                    if m == 0 { tlf!("Changed the level of {n} clip(s)", n) } else { tlf!("Changed the level of {n} clip(s); {m} left alone", n, m) };
                result.remember(ctx);
                Accepted::Close
            }
            Err(error) => {
                let now = Plan::make(app, &self.clips, v);
                if now.listed.is_null() || now.listed == listed {
                    return Accepted::Refused(error.to_string());
                }
                self.show(app, v, now);
                Accepted::Refused(tl!("The clips sound different now. Check the new list, then press OK again.").to_string())
            }
        }
    }
}

/// Open Level Speech for the selected clips. Nothing to level (no audio clip selected): no dialog,
/// the refusal comes back for the status line. Sound that is still loading (the web build) is no such refusal: the
/// dialog opens, says so, and lists the clips once it is there.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let plan = match app.session.execute(CMD, json!({"dryRun": true})) {
        Ok(first) => Plan::from_result(app, &first),
        Err(error) => {
            let plan = Plan::refused(error.to_string());
            if !plan.loading {
                return Err(plan.summary);
            }
            plan
        }
    };
    let (clips, target) = filmcraft_engine::level_speech::defaults(&app.session).map_err(|e| e.to_string())?;
    let clips: Vec<u64> = clips.iter().map(|c| c.0).collect();
    let made_from = Values { target, strength: 0.0, replace: false };
    let plan = Arc::new(Mutex::new(plan));
    let count = clips.len();
    let mut form = HostedParamDialog::command(ctx, "levelSpeech", DialogFields::new(), {
        let plan = plan.clone();
        move |fields| {
            let plan = plan.lock().unwrap_or_else(PoisonError::into_inner);
            let mut rows = vec![
                Param::content_line("count", tlf!("{n} audio clip(s) selected.", n = count)).full_width(),
                Param::content_line("measuredAs", plan.reading.clone()).full_width(),
                Param::number("target", tl!("Target loudness (LUFS)"), made_from.target, 0.1, 1).bounds(Some(-40.0), Some(-5.0)),
                Param::number("strength", tl!("Even out inside each clip (%)"), 0.0, 1.0, 0).bounds(Some(0.0), Some(100.0)),
                Param::new("replaceKeyframes", tl!("Replace volume keyframes that are already there"), ParamKind::bool(false)),
                Param::read_only_text("summary", "", if plan.measuring { tl!("Measuring…").to_string() } else { plan.summary.clone() }).full_width(),
            ];
            let (change, alone): (Vec<&Row>, Vec<&Row>) = plan.rows.iter().partition(|r| !r.skipped);
            section(&mut rows, tl!("Change").to_string(), "clip", &change);
            section(&mut rows, tl!("Left Alone").to_string(), "skipped", &alone);
            ParamDialog::command("levelSpeech", tl!("Level Speech"), rows)
                .values(Bind::bound(fields))
                // not while the list is of another strength than the field holds: OK writes what the list shows
                .ok_enabled(plan.changed > 0 && !plan.measuring)
                .remember(SaveKey::new("filmcraft.levelSpeech"))
                .remember_for(Lifetime::Saved)
                .shaped(command_forms::width(command_forms::MENU_DIALOG))
        }
    });
    let (rows, values, built_in) = preset_lists(app);
    form.set_presets(rows, values, built_in);
    let owner = LevelSpeechForm {
        clips,
        epoch: app.session.document_epoch,
        sequence: app.session.state.active_sequence,
        made_from,
        made_of: Arc::downgrade(&app.session.project),
        made_with_proxies: app.session.media.use_proxies(),
        waiting: None,
        again_at: None,
        plan,
    };
    command_forms::open(app, ctx, form, Box::new(owner))
}
