use super::settings::{settings_form, unlabelled};
use super::{FilmcraftApp, Value, apply_preset, json};
use craft::host::PickRequest;
use craft::theme::variant::Tone;
use craft::ui::buttons::{Button, Link};
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _, Sizing, clicked};
use craft::ui::display::Text;
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::pickers::Select;
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------------------------
// the YouTube destination (storytold/filmcraft#2626): sign-in and the video's details in the
// middle column; Export uploads the file once it is written (`publish.youtube.upload` with
// `afterJob`)
// ---------------------------------------------------------------------------------------------

/// The YouTube destination's settings (`ui.set {"export": {"youtube": {…}}}`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct YoutubeUi {
    /// Upload after the export.
    pub enabled: bool,
    /// `video` | `short`: what the export is made for. Choosing one applies its export preset;
    /// YouTube itself makes a square or vertical video of at most 3 minutes a Short.
    pub kind: String,
    /// Empty: the file name.
    pub title: String,
    pub description: String,
    /// Comma-separated.
    pub tags: String,
    /// `private` | `unlisted` | `public`.
    pub privacy: String,
    pub made_for_kids: bool,
    /// The last upload's address, or why it failed.
    pub last_upload: String,
    /// `publish.youtube.status`, asked again after every account change.
    #[serde(skip)]
    pub status: Option<Value>,
    /// The sign-in and upload jobs started here, followed until they finish.
    #[serde(skip)]
    pub sign_in_job: Option<u64>,
    #[serde(skip)]
    pub upload_job: Option<u64>,
}

impl Default for YoutubeUi {
    fn default() -> Self {
        YoutubeUi {
            enabled: false,
            kind: VIDEO.into(),
            title: String::new(),
            description: String::new(),
            tags: String::new(),
            privacy: "private".into(),
            made_for_kids: false,
            last_upload: String::new(),
            status: None,
            sign_in_job: None,
            upload_job: None,
        }
    }
}

const PRIVACY: [(&str, &str); 3] = [("private", "Private"), ("unlisted", "Unlisted"), ("public", "Public")];

pub const VIDEO: &str = "video";
pub const SHORT: &str = "short";
const KINDS: [(&str, &str); 2] = [(VIDEO, "Video (16:9)"), (SHORT, "Short (9:16)")];
/// The export preset each kind applies: the first one the library has (YouTube's own Shorts
/// preset where it exists, else the vertical social one).
const VIDEO_PRESETS: [&str; 1] = ["YouTube 1080p Full HD"];
const SHORT_PRESETS: [&str; 2] = ["YouTube Shorts 1080×1920", "Social Vertical 1080×1920"];
/// YouTube shows a square or vertical video up to this long as a Short
/// (<https://support.google.com/youtube/answer/15424877>).
const SHORT_MAX_SECONDS: f64 = 180.0;

/// The export's frame size and length in seconds.
fn shape(app: &FilmcraftApp) -> Option<(u32, u32, f64)> {
    let q = app.session.active_sequence()?;
    let r = app.ui.export.settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate);
    let (start, end) = super::preview::range_ticks(&app.ui.export, q);
    Some((r.width, r.height, (end - start).seconds()))
}

/// Why YouTube won't show this export as a Short, if it won't.
fn not_a_short(shape: Option<(u32, u32, f64)>) -> Option<String> {
    let (w, h, seconds) = shape?;
    if h < w {
        return Some(tlf!("A Short needs a vertical or square frame; this export is {w}×{h}", w, h));
    }
    // a frame's rounding over three minutes still counts as three minutes
    if seconds > SHORT_MAX_SECONDS + 0.05 {
        let s = seconds.ceil() as u64;
        return Some(tlf!("A Short can be at most 3 minutes long; this export is {d}", d = format!("{}:{:02}", s / 60, s % 60)));
    }
    None
}

/// `publish.youtube.status`, asked once and again after each change.
fn status(app: &mut FilmcraftApp) -> Value {
    if let Some(s) = &app.ui.export.youtube.status {
        return s.clone();
    }
    let s = app.session.execute("publish.youtube.status", json!({})).unwrap_or_default();
    app.ui.export.youtube.status = Some(s.clone());
    s
}

/// Whether this build can publish (feature `publish`); without it there is no YouTube destination.
/// Asking doesn't open the credential store: that waits until YouTube is chosen.
pub(super) fn available() -> bool {
    filmcraft_engine::publish::available()
}

fn job_json(app: &FilmcraftApp, id: u64) -> Option<Value> {
    app.session.jobs.iter().find(|j| j.id == id).map(|j| j.to_json())
}

fn running(app: &FilmcraftApp, id: Option<u64>) -> bool {
    id.and_then(|id| job_json(app, id)).is_some_and(|j| j["finished"] != true)
}

/// Follow the sign-in and upload jobs: when one finishes, ask for the account again and say how
/// it went in the status bar.
pub(super) fn poll(app: &mut FilmcraftApp) {
    if let Some(j) = app.ui.export.youtube.sign_in_job.and_then(|id| job_json(app, id)).filter(|j| j["finished"] == true) {
        app.ui.export.youtube.sign_in_job = None;
        app.ui.export.youtube.status = None;
        app.ui.status = j["status"].as_str().unwrap_or_default().to_string();
    }
    if let Some(j) = app.ui.export.youtube.upload_job.and_then(|id| job_json(app, id)).filter(|j| j["finished"] == true) {
        let yt = &mut app.ui.export.youtube;
        yt.upload_job = None;
        // a refused account is forgotten by the job
        yt.status = None;
        yt.last_upload = match j["result"]["path"].as_str() {
            Some(url) => url.to_string(),
            None => j["status"].as_str().unwrap_or_default().to_string(),
        };
        app.ui.status = j["status"].as_str().unwrap_or_default().to_string();
    }
}

/// The video's title: the one typed, else the file name.
fn title(app: &FilmcraftApp) -> String {
    let yt = &app.ui.export.youtube;
    let typed = yt.title.trim();
    if typed.is_empty() { app.ui.export.file_name.trim().to_string() } else { typed.to_string() }
}

/// The video's details as `publish.youtube.check` and `publish.youtube.upload` take them.
fn details(app: &FilmcraftApp) -> Value {
    let yt = &app.ui.export.youtube;
    let tags: Vec<&str> = yt.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
    json!({
        "title": title(app),
        "description": yt.description,
        "tags": tags,
        "privacy": yt.privacy,
        // the user picked Public on this page, where the choice is shown
        "confirmPublic": yt.privacy == "public",
        "madeForKids": yt.made_for_kids,
    })
}

/// Why Export can't upload to YouTube now (it would export the file and then fail), if it can't:
/// the account and the details go through the same checks as the upload.
pub(super) fn not_ready(app: &mut FilmcraftApp) -> Option<String> {
    if !app.ui.export.youtube.enabled || !available() {
        return None;
    }
    let account = status(app);
    if let Some(e) = account["error"].as_str() {
        return Some(e.to_string());
    }
    if account["signedIn"] != true {
        return Some(tl!("Sign in to YouTube first (Destinations: YouTube)").to_string());
    }
    if title(app).is_empty() {
        return Some(tl!("Give the YouTube video a title").to_string());
    }
    if let Err(e) = app.session.execute("publish.youtube.check", details(app)) {
        return Some(e.to_string());
    }
    if app.ui.export.youtube.kind == SHORT {
        return not_a_short(shape(app));
    }
    None
}

/// After `file.exportMedia` started job `export` writing `path`: upload the file once it is written.
pub(super) fn upload_after(app: &mut FilmcraftApp, export: u64, path: &str) {
    if !app.ui.export.youtube.enabled || !available() {
        return;
    }
    let mut p = details(app);
    p["path"] = json!(path);
    p["afterJob"] = json!(export);
    match app.session.execute("publish.youtube.upload", p) {
        Ok(v) => app.ui.export.youtube.upload_job = v["job"].as_u64(),
        Err(e) => app.ui.status = e.to_string(),
    }
}

enum Action {
    ChooseClient,
    Kind(&'static str),
    SignIn,
    CancelSignIn,
    SignOut,
    AskAgain,
    Open(String),
}

/// The account: the client file, then signing in, then signing out.
fn account(ui: &mut egui::Ui, st: &Value, signing_in: bool, uploading: bool, action: &mut Option<Action>) {
    let mut button = |ui: &mut egui::Ui, key: &'static str, label: &str, enabled: bool, then: Action| {
        if clicked(&Button::new(label.to_owned()).enabled(enabled).automation_key(key).show(ui)) {
            *action = Some(then);
        }
    };
    let problems = [("oldFiles", "export.youtube.oldFiles"), ("error", "export.youtube.accountError")];
    let mut ask_again = false;
    for (field, key) in problems {
        if let Some(why) = st[field].as_str() {
            Text::new(why.to_owned()).role(TypeRole::Caption).tone(Tone::Bad).automation_key(key).show(ui);
            ask_again = true;
        }
    }
    if ask_again {
        button(ui, "export.youtube.askAgain", tl!("Try Again"), true, Action::AskAgain);
    }
    if st["error"].is_string() {
        // who is signed in isn't known
    } else if st["client"].is_null() {
        Text::new(tl!("Choose the OAuth client file (a Desktop app client) you downloaded from Google Cloud.")).role(TypeRole::Caption).show(ui);
        button(ui, "export.youtube.client", tl!("Choose Client File…"), true, Action::ChooseClient);
    } else if signing_in {
        Text::new(tl!("Finish signing in in your browser…")).show(ui);
        button(ui, "export.youtube.cancelSignIn", tl!("Cancel"), true, Action::CancelSignIn);
    } else if st["signedIn"] == true {
        Text::new(tl!("Signed in")).tone(Tone::Good).show(ui);
        button(ui, "export.youtube.signOut", tl!("Sign Out"), !uploading, Action::SignOut);
    } else {
        Text::new(tl!("Not signed in")).show(ui);
        button(ui, "export.youtube.signIn", tl!("Sign In…"), true, Action::SignIn);
        button(ui, "export.youtube.client", tl!("Change Client File…"), true, Action::ChooseClient);
    }
}

/// What YouTube will make of the file: a Short that isn't one, or a video that is one.
fn kind_note(kind: &str, shape: Option<(u32, u32, f64)>) -> Option<(String, Tone)> {
    match (kind == SHORT, not_a_short(shape)) {
        (true, Some(why)) => Some((why, Tone::Bad)),
        (true, None) => Some((tl!("YouTube shows a vertical or square video of up to 3 minutes as a Short.").to_string(), Tone::Neutral)),
        (false, None) if shape.is_some() => {
            Some((tl!("This export is vertical or square and at most 3 minutes long, so YouTube will show it as a Short.").to_string(), Tone::Neutral))
        }
        (false, _) => None,
    }
}

/// A list of `choices` (key, label) showing the one whose key is `current`; returns the key picked.
fn choose(ui: &mut egui::Ui, name: &str, key: &'static str, current: &str, choices: &[(&'static str, &'static str)]) -> Option<&'static str> {
    let entries: Vec<_> =
        choices.iter().enumerate().map(|(i, (_, label))| Entry::new(i, crate::i18n::t(label).to_string()).key(format!("option.{i}"))).collect();
    let at = choices.iter().position(|(k, _)| *k == current).unwrap_or(0);
    let picked = Select::new(name.to_owned(), Bind::given(at), &entries).sizing(Sizing::Content).automation_key(key).show(ui).value().copied();
    picked.and_then(|i| choices.get(i)).map(|(k, _)| *k)
}

pub(super) fn youtube_column(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let st = status(app);
    let signing_in = running(app, app.ui.export.youtube.sign_in_job);
    let uploading = running(app, app.ui.export.youtube.upload_job);
    let file_name = app.ui.export.file_name.clone();
    let shape = shape(app);
    let mut action = None;
    let yt = &mut app.ui.export.youtube;
    Text::new(tl!("YouTube")).role(TypeRole::Title).show(ui);
    settings_form(ui, |ui| {
        FieldGroup::new(tl!("YouTube")).show(ui, |ui, _| {
            // in a row, the check box shows its own text
            unlabelled(tl!("Upload")).show(ui, |ui, _| {
                Row::new().show(ui, |ui, _| {
                    Checkbox::new(Bind::bound(&mut yt.enabled))
                        .label(tl!("Upload to YouTube after the export"))
                        .automation_key("export.youtube.enabled")
                        .show(ui);
                });
            });
            Field::new(tl!("Account")).show(ui, |ui, _| {
                Stack::new().show(ui, |ui, _| account(ui, &st, signing_in, uploading, &mut action));
            });
            Field::new(tl!("Type")).show(ui, |ui, _| {
                if let Some(kind) = choose(ui, tl!("Type"), "export.youtube.kind", &yt.kind, &KINDS) {
                    action = Some(Action::Kind(kind));
                }
            });
            if let Some((note, tone)) = kind_note(&yt.kind, shape) {
                unlabelled(tl!("Type")).show(ui, |ui, _| {
                    Text::new(note.clone()).role(TypeRole::Caption).tone(tone).automation_key("export.youtube.kindNote").show(ui);
                });
            }
            Field::new(tl!("Title")).show(ui, |ui, _| {
                TextField::new(tl!("Title"), Bind::bound(&mut yt.title)).placeholder(file_name.clone()).automation_key("export.youtube.title").show(ui);
            });
            Field::new(tl!("Description")).show(ui, |ui, _| {
                TextField::new(tl!("Description"), Bind::bound(&mut yt.description)).lines(4).automation_key("export.youtube.description").show(ui);
            });
            Field::new(tl!("Tags")).show(ui, |ui, _| {
                TextField::new(tl!("Tags"), Bind::bound(&mut yt.tags)).placeholder(tl!("Comma-separated")).automation_key("export.youtube.tags").show(ui);
            });
            Field::new(tl!("Visibility")).show(ui, |ui, _| {
                if let Some(privacy) = choose(ui, tl!("Visibility"), "export.youtube.privacy", &yt.privacy, &PRIVACY) {
                    yt.privacy = privacy.into();
                }
            });
            Field::new(tl!("Audience")).show(ui, |ui, _| {
                Row::new().show(ui, |ui, _| {
                    Checkbox::new(Bind::bound(&mut yt.made_for_kids)).label(tl!("Made for kids")).automation_key("export.youtube.madeForKids").show(ui);
                });
            });
            unlabelled(tl!("YouTube")).show(ui, |ui, _| {
                Text::new(tl!("Export writes the file, then uploads it. A private video is visible only to you until you change it in YouTube Studio."))
                    .role(TypeRole::Caption)
                    .show(ui);
            });
            if !yt.last_upload.is_empty() {
                Field::new(tl!("Last upload")).show(ui, |ui, _| {
                    if !yt.last_upload.starts_with("https://") {
                        Text::new(yt.last_upload.clone()).role(TypeRole::Caption).tone(Tone::Bad).automation_key("export.youtube.lastUpload").show(ui);
                    } else if clicked(&Link::new(yt.last_upload.clone()).automation_key("export.youtube.lastUpload").show(ui)) {
                        action = Some(Action::Open(yt.last_upload.clone()));
                    }
                });
            }
        });
    });
    let result = match action {
        None => return,
        Some(Action::Kind(kind)) => {
            app.ui.export.youtube.kind = kind.into();
            let presets: &[&str] = if kind == SHORT { &SHORT_PRESETS } else { &VIDEO_PRESETS };
            if let Some(name) = presets.iter().find(|n| app.session.export_presets.find(n).is_some())
                && apply_preset(app, name)
            {
                app.ui.status = tlf!("Export preset: {name}", name = crate::i18n::t(name));
            }
            return;
        }
        Some(Action::ChooseClient) => {
            let request = PickRequest::open("youtubeClient").filter(tl!("OAuth client file"), &["json"]);
            app.pick_ui(request, |app, picked| {
                let Some(path) = picked.first_path().map(|p| p.to_string_lossy().into_owned()) else { return };
                if let Err(e) = app.session.execute("publish.youtube.setClient", json!({"path": path})) {
                    app.ui.status = e.to_string();
                }
                app.ui.export.youtube.status = None;
            });
            return;
        }
        Some(Action::SignIn) => app.session.execute("publish.youtube.signIn", json!({})).map(|v| app.ui.export.youtube.sign_in_job = v["job"].as_u64()),
        Some(Action::CancelSignIn) => match app.ui.export.youtube.sign_in_job {
            Some(id) => app.session.execute("jobs.cancel", json!({"job": id})).map(drop),
            None => Ok(()),
        },
        Some(Action::SignOut) => app.session.execute("publish.youtube.signOut", json!({})).map(drop),
        Some(Action::AskAgain) => Ok(()),
        Some(Action::Open(url)) => {
            crate::links::open(app, ui.ctx(), &url);
            return;
        }
    };
    app.ui.export.youtube.status = None;
    if let Err(e) = result {
        app.ui.status = e.to_string();
    }
}
