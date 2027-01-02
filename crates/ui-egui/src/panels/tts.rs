//! Text to Speech panel: write what the narrator says, pick a language, voice, vocal pitch and pace,
//! hear it, and save it as a narration clip. Selecting a narration clip on the timeline loads its
//! script and settings here (and brings the panel forward), and Save regenerates it in place.
//! Every action is a `tts.*` command, so the panel, MCP and the control channel share one path.
//!
//! Synthesis runs as a background job (`tts.render`); when it finishes, the panel runs the action
//! (preview, create or edit), which then uses the cached audio, so the window never stalls. The
//! natural voices need a one-time download that the user confirms in the panel (size, source,
//! licence); it runs as a job with progress and Cancel.
//!
//! Automation ids: `tts.language`, `tts.voice`, `tts.hearVoice`, `tts.advanced` (twirl),
//! `tts.pitch`, `tts.pace`, `tts.text`, `tts.addPause`, `tts.preview`, `tts.save`, `tts.new`,
//! `tts.download`, `tts.download.confirm`, `tts.download.cancel`, `tts.download.dismiss`.

use craft::behavior::IconId;
use craft::theme::variant::{Emphasis, Tone};
use craft::theme::{ControlSize, Variant};
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, FieldLayout, Gap, Props as _, Show as _, ShowContainer as _, Sizing};
use craft::ui::display::{Icon, Progress, Shade, Text};
use craft::ui::form::{Field, FieldDecimals, SliderField, SliderFieldLayout};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::notices::{Notice, NoticeAction, NoticeLayout};
use craft::ui::pickers::Select;
use craft::ui::primitives::IconSpec;
use craft::ui::sections::{FooterEdge, Panel, Section};
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use craft::ui::value_drag::SliderThumb;
use filmcraft_project::{ClipId, VocalPitch};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::FilmcraftApp;

/// What the panel is writing (UI state, serde so agents can read it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TtsDraft {
    pub text: String,
    pub language: String,
    pub voice: String,
    pub pitch: VocalPitch,
    pub pace: f64,
    pub advanced_open: bool,
    /// The narration clip and item the draft was loaded from (None: a new narration).
    pub loaded_from: Option<(u64, u64)>,
    /// An action waiting for its synthesis job.
    pub pending: Option<Pending>,
    /// The download confirmation is showing.
    pub confirm_download: bool,
    /// The running natural-voice download job.
    pub download_job: Option<u64>,
}

/// A command to run when the synthesis job `job` finishes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub cmd: String,
    pub params: serde_json::Value,
    /// Play the preview afterwards.
    pub play: bool,
    pub job: u64,
}

impl Default for TtsDraft {
    fn default() -> Self {
        TtsDraft {
            text: String::new(),
            language: "en-US".into(),
            voice: if natural_installed() { "kokoro-heart".into() } else { filmcraft_tts::default_voice_id().into() },
            pitch: VocalPitch::Default,
            pace: 1.0,
            advanced_open: true,
            loaded_from: None,
            pending: None,
            confirm_download: false,
            download_job: None,
        }
    }
}

impl TtsDraft {
    fn params(&self) -> serde_json::Value {
        json!({"text": self.text, "voice": self.voice, "pitch": self.pitch.id(), "pace": self.pace})
    }
}

/// The natural voice package is downloaded.
fn natural_installed() -> bool {
    filmcraft_engine::transcript::models_dir().as_deref().is_some_and(filmcraft_tts::catalog::installed)
}

/// This build can download and run the natural voices (`neural-voices` on the engine).
fn natural_voices_available() -> bool {
    filmcraft_engine::narration::natural_voices_available()
}

/// The panel offers the download only when this build includes the feature and the package is not installed.
fn offer_natural_download(available: bool, installed: bool) -> bool {
    available && !installed
}

/// State of job `id`: `None` while running, else its result.
fn job_outcome(app: &FilmcraftApp, id: u64) -> Option<Result<(), String>> {
    use std::sync::atomic::Ordering;
    let Some(j) = app.session.jobs.iter().find(|j| j.id == id) else { return Some(Err("the job disappeared".into())) };
    if !j.progress.finished.load(Ordering::Relaxed) {
        return None;
    }
    Some(match &*j.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e.clone()),
        None => Err("the job stopped".into()),
    })
}

/// Start an action: synthesize in the background (or reuse the cache), then run `cmd`.
fn start(app: &mut FilmcraftApp, cmd: &str, params: serde_json::Value, play: bool) {
    let mut render = params.clone();
    if let Some(o) = render.as_object_mut() {
        o.remove("dir");
        o.remove("time");
    }
    match app.session.execute("tts.render", render) {
        Ok(r) => match r["job"].as_u64() {
            Some(job) => {
                app.ui.tts.pending = Some(Pending { cmd: cmd.to_string(), params, play, job });
                app.ui.status = tl!("Synthesizing narration…").into();
            }
            None => run_now(app, cmd, params, play),
        },
        Err(e) => app.ui.status = e.to_string(),
    }
}

fn run_now(app: &mut FilmcraftApp, cmd: &str, params: serde_json::Value, play: bool) {
    match app.session.execute(cmd, params) {
        Ok(r) => {
            if play {
                if let Err(e) = app.play_tts_preview() {
                    app.ui.status = e;
                }
            } else {
                app.ui.status = match cmd {
                    "tts.create" => tlf!("Narration added on {track}", track = r["track"].as_str().unwrap_or(tl!("an audio track"))),
                    _ => tl!("Narration updated").into(),
                };
            }
        }
        Err(e) => app.ui.status = e.to_string(),
    }
}

/// Finish a pending action whose synthesis job is done.
fn poll(app: &mut FilmcraftApp) {
    if let Some(p) = app.ui.tts.pending.clone() {
        match job_outcome(app, p.job) {
            None => {}
            Some(Ok(())) => {
                app.ui.tts.pending = None;
                run_now(app, &p.cmd, p.params, p.play);
            }
            Some(Err(e)) => {
                app.ui.tts.pending = None;
                app.ui.status = tlf!("Text to Speech: {error}", error = e);
            }
        }
    }
    if let Some(j) = app.ui.tts.download_job
        && let Some(r) = job_outcome(app, j)
    {
        app.ui.tts.download_job = None;
        app.ui.status = match r {
            Ok(()) => tl!("Natural voices installed").into(),
            Err(e) => tlf!("Download of the natural voices failed: {error}", error = e),
        };
    }
}

/// The selected narration clip and its item, if any.
fn selected_narration(app: &FilmcraftApp) -> Option<(ClipId, u64)> {
    let clip = filmcraft_engine::narration::target_clip(&app.session, &serde_json::Value::Null)?;
    let item = app.session.active_sequence()?.find_item(clip)?.1.item;
    Some((clip, item.0))
}

/// Load the selected narration clip into the draft when the selection moves to a different one,
/// and bring the panel forward. Runs every frame, also when the panel is hidden.
pub fn follow_selection(app: &mut FilmcraftApp) {
    poll(app);
    let sel = selected_narration(app);
    match sel {
        Some((clip, item)) if app.ui.tts.loaded_from != Some((clip.0, item)) => {
            let first_time = app.ui.tts.loaded_from.map(|(c, _)| c) != Some(clip.0);
            if let Some(n) = app.session.project.narrations.get(&filmcraft_project::ItemId(item)).cloned() {
                let d = &mut app.ui.tts;
                d.text = n.text;
                d.language = n.language;
                d.voice = n.voice;
                d.pitch = n.pitch;
                d.pace = n.pace;
                d.loaded_from = Some((clip.0, item));
                if first_time {
                    app.show_panel(crate::dock::PanelKind::TextToSpeech);
                }
            }
        }
        None if app.ui.tts.loaded_from.is_some() => {
            // deselected: keep the text so it can be saved as a new narration
            app.ui.tts.loaded_from = None;
        }
        _ => {}
    }
}

enum Action {
    Run(&'static str, serde_json::Value, bool),
    New,
    Download,
    CancelDownload,
}

/// Show the narration editor in the panel's available room.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let models = filmcraft_engine::transcript::models_dir();
    let available = natural_voices_available();
    let voices = filmcraft_tts::voices_in(models.as_deref());
    let installed = models.as_deref().is_some_and(filmcraft_tts::catalog::installed);
    let busy = app.ui.tts.pending.is_some();
    let download = app
        .ui
        .tts
        .download_job
        .and_then(|id| app.session.jobs.iter().find(|j| j.id == id))
        .map(|j| (j.progress.fraction(), j.progress.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()));
    let editing = app.ui.tts.loaded_from.map(|(c, _)| c);
    let has_sequence = app.session.active_sequence().is_some();
    let mut actions = Vec::new();
    let d = &mut app.ui.tts;
    let natural = filmcraft_tts::catalog::find(&d.voice).is_some();
    let can_say = filmcraft_tts::check_text(&d.text).is_ok() && (!natural || installed) && !busy;
    let footer_action = std::cell::Cell::new(None);
    let languages: Vec<_> = filmcraft_tts::LANGUAGES.iter().map(|(id, name)| Entry::new((*id).to_string(), crate::i18n::t(name).to_owned())).collect();
    let mut voice_entries = Vec::new();
    for (engine, heading) in [("neural", tl!("Natural voices")), ("basic", tl!("Basic voices (built in)"))] {
        if engine == "neural" && !available {
            continue;
        }
        voice_entries.push(Entry::heading(heading));
        for v in voices.iter().filter(|v| v.language == d.language && v.engine == engine) {
            let label = if v.engine == "neural" && !v.installed {
                crate::i18n::fmt(tl!("{voice} (download)"), &[("voice", crate::i18n::t(v.name))])
            } else {
                crate::i18n::t(v.name).to_string()
            };
            voice_entries.push(Entry::new(v.id.to_string(), label).description(crate::i18n::t(v.description).to_owned()));
        }
    }
    let pitches: Vec<_> = VocalPitch::ALL.into_iter().map(|p| Entry::new(p, crate::i18n::t(p.label()).to_owned())).collect();
    // Production ended the scrolling form 10 px above Preview and Add to timeline, so the form's cut edge stands clear
    // of them.
    Panel::new(tl!("Text to Speech"))
        .footer_edge(FooterEdge::Spaced)
        .footer(|ui, _| {
            Row::new().fill_width().show(ui, |ui, _| {
                // While a narration is synthesized the button says so, its glyph kept and dimmed, as production's.
                if Button::new(if busy { tl!("Synthesizing…") } else { tl!("Preview") }).icon(IconId::new("play_filled"))
                    .enabled(can_say).sizing(Sizing::FillWidth).automation_key("tts.preview").show(ui).clicked() {
                    footer_action.set(Some(false));
                }
                if Button::new(if editing.is_some() { tl!("Save") } else { tl!("Add to timeline") })
                    .variant(Variant::PRIMARY).icon(IconId::new("plus")).enabled(can_say && has_sequence)
                    .sizing(Sizing::FillWidth).automation_key("tts.save").show(ui).clicked() {
                    footer_action.set(Some(true));
                }
            });
        })
        .show(ui, |ui, _| {
            // The label groups stand a section apart, as production's form spaced them.
            Stack::new().gap(Gap::Section).show(ui, |ui, _| {
                Row::new().fill_width().show(ui, |ui, _| {
                    Text::new(if editing.is_some() { tl!("Editing the selected narration") } else { tl!("New narration") }).role(TypeRole::Caption).shade(Shade::Muted).sizing(Sizing::FillWidth).show(ui);
                    if editing.is_some() && Button::new(tl!("New")).size(ControlSize::Sm).automation_key("tts.new").show(ui).clicked() {
                        actions.push(Action::New);
                    }
                });
                Field::new(tl!("Language")).layout(FieldLayout::Above).show(ui, |ui, _| {
                    Select::new(tl!("Language"), Bind::bound(&mut d.language), &languages).sizing(Sizing::FillWidth).automation_key("tts.language").show(ui);
                });
                Field::new(tl!("Voice")).layout(FieldLayout::Above).show(ui, |ui, _| {
                    Select::new(tl!("Voice"), Bind::bound(&mut d.voice), &voice_entries).sizing(Sizing::FillWidth).automation_key("tts.voice").show(ui);
                });
                if !available {
                    Text::new(tl!("Natural voices are not included in this build.")).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                }
                let natural = filmcraft_tts::catalog::find(&d.voice).is_some();
                if natural && offer_natural_download(available, installed) {
                    if let Some((frac, status)) = &download {
                        let shown = Notice::new(Tone::Neutral, status.clone()).layout(NoticeLayout::Inline)
                            .content(Progress::new(*frac), |_| {})
                            .action(NoticeAction::new(tl!("Cancel")).part("cancel")).automation_key("tts.download").show(ui);
                        if shown.action == Some(0) { actions.push(Action::CancelDownload); }
                    } else if d.confirm_download {
                        let mb = format!("{:.0}", filmcraft_tts::catalog::size() as f64 / 1e6);
                        let message = crate::i18n::fmt(tl!("Download the natural voices? {mb} MB, once."), &[("mb", &mb)]);
                        let detail = crate::i18n::fmt(tl!("From {source} and github.com/cmusphinx/cmudict (pronunciations). Licence: {licence}. Every file is checked against a pinned SHA-256."), &[("source", filmcraft_tts::catalog::SOURCE), ("licence", filmcraft_tts::catalog::LICENSE)]);
                        let shown = Notice::new(Tone::Neutral, message).layout(NoticeLayout::Inline).content(Text::new(detail), |_| {})
                            .action(NoticeAction::new(tl!("Download")).part("confirm"))
                            .action(NoticeAction::new(tl!("Cancel")).part("dismiss")).automation_key("tts.download").show(ui);
                        match shown.action { Some(0) => actions.push(Action::Download), Some(1) => d.confirm_download = false, _ => {} }
                    } else {
                        let mb = format!("{:.0}", filmcraft_tts::catalog::size() as f64 / 1e6);
                        let label = crate::i18n::fmt(tl!("Download natural voices ({mb} MB)…"), &[("mb", &mb)]);
                        let mut clicked = false;
                        Notice::new(Tone::Neutral, tl!("Natural voices need a one-time download.")).layout(NoticeLayout::Inline)
                            .content(Button::new(label).automation_key("tts.download"), |out| clicked = out.clicked()).show(ui);
                        if clicked { d.confirm_download = true; }
                    }
                }
                if Button::new(tl!("Hear this voice")).variant(Variant::look(Emphasis::Ghost, Tone::Accent))
                    .icon(IconId::new("play_filled")).enabled((!natural || installed) && !busy).automation_key("tts.hearVoice").show(ui).clicked() {
                    actions.push(Action::Run("tts.preview", json!({"sample": true, "voice": d.voice, "pitch": d.pitch.id(), "pace": d.pace}), true));
                }
                // A disclosure within the form, unruled, as Export's sections (production drew both with one header).
                Section::new(tl!("Advanced")).quiet_header().open(Bind::bound(&mut d.advanced_open)).automation_key("tts.advanced").show(ui, |ui, _| {
                    Stack::new().fill_width().gap(Gap::Section).show(ui, |ui, _| {
                        Field::new(tl!("Vocal pitch")).layout(FieldLayout::Above).show(ui, |ui, _| {
                            Select::new(tl!("Vocal pitch"), Bind::bound(&mut d.pitch), &pitches).sizing(Sizing::FillWidth).automation_key("tts.pitch").show(ui);
                        });
                        // The caption above, then the slider and its number at the end of one line, the step's decimals ("1.00×")
                        Field::new(tl!("Pace")).layout(FieldLayout::Above).show(ui, |ui, _| {
                            SliderField::new(tl!("Pace"), Bind::bound(&mut d.pace), filmcraft_tts::MIN_PACE..=filmcraft_tts::MAX_PACE)
                                .step(0.05).unit("×").layout(SliderFieldLayout::Inline).field_decimals(FieldDecimals::Step).thumb(SliderThumb::Tab)
                                .marks_labelled([(0.5, "0.5×"), (1.0, "1×"), (2.0, "2×")]).automation_key("tts.pace").show(ui);
                        });
                    });
                });
                Row::new().fill_width().show(ui, |ui, _| {
                    Text::new(tl!("Text")).sizing(Sizing::FillWidth).show(ui);
                    if Button::new(tl!("Add pause")).size(ControlSize::Sm).automation_key("tts.addPause").show(ui).clicked() {
                        if !d.text.is_empty() && !d.text.ends_with(' ') { d.text.push(' '); }
                        d.text.push_str(filmcraft_tts::script::PAUSE_MARKER);
                        d.text.push(' ');
                    }
                    Icon::new(IconSpec::svg(IconId::new("info"))).label(tl!("Add pause inserts [pause 1s]. Change the number for a longer or shorter pause, e.g. [pause 500ms] or [pause 2s].")).show(ui);
                });
                TextField::new(tl!("Text"), Bind::bound(&mut d.text)).lines(8).limit(filmcraft_tts::MAX_TEXT_BYTES).sizing(Sizing::FillWidth)
                    .placeholder(tl!("Type what you want the voice to say")).automation_key("tts.text").show(ui);
            });
        });
    if let Some(save) = footer_action.get() {
        let mut params = d.params();
        if save {
            if let Some(clip) = editing {
                params["clip"] = json!(clip);
                actions.push(Action::Run("tts.edit", params, false));
            } else {
                actions.push(Action::Run("tts.create", params, false));
            }
        } else {
            actions.push(Action::Run("tts.preview", params, true));
        }
    }
    for a in actions {
        match a {
            Action::New => {
                let keep = (app.ui.tts.language.clone(), app.ui.tts.voice.clone(), app.ui.tts.pitch, app.ui.tts.pace);
                app.session.state.selection.clear();
                let dl = app.ui.tts.download_job;
                app.ui.tts = TtsDraft { language: keep.0, voice: keep.1, pitch: keep.2, pace: keep.3, download_job: dl, ..Default::default() };
            }
            Action::Run(cmd, p, play) => start(app, cmd, p, play),
            Action::Download => {
                app.ui.tts.confirm_download = false;
                match app.session.execute("tts.downloadVoices", json!({})) {
                    Ok(r) => app.ui.tts.download_job = r["job"].as_u64(),
                    Err(e) => app.ui.status = e.to_string(),
                }
            }
            Action::CancelDownload => {
                if let Some(id) = app.ui.tts.download_job
                    && let Some(j) = app.session.jobs.iter().find(|j| j.id == id)
                {
                    j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }
}
