//! Software updates, background check at startup, and startup prompt modal.

use serde_json::Value;

use crate::FilmcraftApp;

#[cfg(not(target_arch = "wasm32"))]
use craft::ui::dialog::DialogHost;
#[cfg(not(target_arch = "wasm32"))]
use craft::update::stack_dialogs::{CheckChoice, UpdateCheckDialog, UpdateWords};
#[cfg(not(target_arch = "wasm32"))]
use craft::update::updater::{Action, Status, Updater};

#[cfg_attr(target_arch = "wasm32", derive(Default))]
pub(crate) struct Runtime {
    #[cfg(not(target_arch = "wasm32"))]
    updater: Updater,
    /// The update prompt and the check result dialog.
    #[cfg(not(target_arch = "wasm32"))]
    dialogs: DialogHost,
    /// The desktop app opts in at launch if the saved preference allows it.
    #[cfg(not(target_arch = "wasm32"))]
    startup_check: bool,
    /// The Nightly channel is updated by ArtCraft Launcher, never by this app's updater.
    #[cfg(not(target_arch = "wasm32"))]
    disabled: bool,
    #[cfg(not(target_arch = "wasm32"))]
    check_requested: bool,
    /// The context of the last frame, to wake the UI when a check is queued from a menu callback.
    #[cfg(not(target_arch = "wasm32"))]
    repaint: Option<egui::Context>,
    pub(crate) manual_window_open: bool,
    /// A status the control channel holds in place of the updater's (`ui.set {updater}`); the
    /// check result dialog shows it until it is closed or cleared.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) status_override: Option<Status>,
    /// The interface-language generation the check dialog's words were resolved for.
    #[cfg(not(target_arch = "wasm32"))]
    words_generation: u64,
}

/// `ui.set {updater}`: puts the updater in a status without the network, or `null` to clear it.
/// `{status: checking|upToDate|failed|rateLimited|installing|ready|managed|updated|installFailed, detail?}`
/// shows that status in the check result dialog; `{available: {version, tag?, name?, url?}}`
/// offers a release, which opens the startup prompt.
///
/// The request is checked here and applied by the returned step, so a `ui.set` that another key refuses changes nothing.
pub(crate) fn check_status(v: &Value) -> Result<crate::control_holds::Apply, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if v.is_null() {
            return Ok(Box::new(|app: &mut crate::FilmcraftApp| {
                app.updates_rt.status_override = None;
                app.updates_rt.manual_window_open = false;
            }));
        }
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        if let Some(available) = v.get("available") {
            let version = text(available, "version").ok_or("`updater.available` needs `version`")?;
            let release = craft::update::Release {
                tag: text(available, "tag").unwrap_or_else(|| format!("v{version}")),
                version: craft::update::parse_version(&version),
                name: text(available, "name").unwrap_or_else(|| format!("FilmCraft {version}")),
                html_url: text(available, "url").unwrap_or_default(),
                ..Default::default()
            };
            return Ok(Box::new(move |app: &mut crate::FilmcraftApp| app.updates_rt.updater.offer(release)));
        }
        let detail = text(v, "detail").unwrap_or_default();
        let status = match text(v, "status").ok_or("`updater` needs `status` or `available`")?.as_str() {
            "checking" => Status::Checking,
            "upToDate" => Status::UpToDate,
            "failed" => Status::Failed(detail),
            "rateLimited" => Status::RateLimited,
            "installing" => Status::Installing,
            "ready" => Status::Ready,
            "managed" => Status::Managed,
            "updated" => Status::Updated(detail),
            "installFailed" => Status::InstallFailed(detail),
            other => return Err(format!("unknown updater status `{other}`")),
        };
        Ok(Box::new(move |app: &mut crate::FilmcraftApp| app.updates_rt.status_override = Some(status)))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = v;
        Err("the updater is not available in the web build".into())
    }
}

/// The web build derives `Default`: every field it keeps has one. The desktop updater and dialogs need building.
#[cfg(not(target_arch = "wasm32"))]
impl Default for Runtime {
    fn default() -> Self {
        Self {
            updater: Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")).with_translator(translate),
            dialogs: DialogHost::new(),
            startup_check: false,
            disabled: false,
            check_requested: false,
            repaint: None,
            manual_window_open: false,
            status_override: None,
            words_generation: 0,
        }
    }
}

/// The updater's messages under the update prompt in the interface language: craft-update passes its
/// English text and the values of its `{name}` placeholders each time it draws.
#[cfg(not(target_arch = "wasm32"))]
fn translate(text: &str, args: &[(&str, &str)]) -> String {
    crate::i18n::fmt(crate::i18n::t(text), args)
}

/// The check dialog's words in the interface language. Two of them have their wording in the catalogs
/// under FilmCraft's own keys: the menu item with its ellipsis (the dialog's title has none) and the
/// result message that names `{version}` and the app. They are bridged here to the dialog's
/// `{app} {running}` placeholders; a language without those rows keeps the English.
#[cfg(not(target_arch = "wasm32"))]
fn update_words() -> UpdateWords {
    use craft::i18n::{WordSet, Words};
    fn own(key: &str) -> Option<&str> {
        Some(crate::i18n::t(key)).filter(|text| *text != key)
    }
    UpdateWords::english().localized_in(&Words::new(|word| match word.english {
        "Check for Updates" => own("Check for Updates…").map(|text| text.trim_end_matches('…').to_owned()),
        "{app} {running} is the newest version." => own("FilmCraft {version} is currently the newest version available.")
            .map(|text| text.replace("FilmCraft", "{app}").replace("{version}", "{running}")),
        english => Some(crate::i18n::t(english).to_owned()),
    }))
}

/// The English texts of the update dialogs, for the catalog scan (`i18n/tests.rs`): the check
/// dialog's words, and the updater's own messages that `translate` handles. The update prompt's
/// own words are drawn by craft-ui from the host's catalogs, which FilmCraft does not use.
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn update_texts() -> Vec<&'static str> {
    use craft::i18n::WordSet;
    // The two bridged words are looked up under FilmCraft's own catalog keys (`update_words`).
    let mut out: Vec<&'static str> = UpdateWords::WORDS
        .iter()
        .map(|word| match word.english {
            "Check for Updates" => "Check for Updates…",
            "{app} {running} is the newest version." => "FilmCraft {version} is currently the newest version available.",
            english => english,
        })
        .collect();
    out.extend(["Couldn't start the update ({error})", "Save or close your open work first; the update restarts the app."]);
    out
}

impl FilmcraftApp {
    /// Allow the host to request a startup check once it has loaded the preferences.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_startup_update_check(&mut self, on: bool) {
        self.updates_rt.startup_check = on && self.session.prefs.general.check_for_updates_at_startup;
    }

    /// Turn the updater off: a Nightly build is updated by ArtCraft Launcher, and offering stable
    /// releases here would replace it with a different channel.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn disable_updates(&mut self) {
        self.updates_rt.disabled = true;
        self.updates_rt.startup_check = false;
    }
}

pub(crate) fn check(app: &mut FilmcraftApp) -> Result<Value, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.updates_rt.disabled {
            return Err("Updates are managed by ArtCraft Launcher.".into());
        }
        app.updates_rt.check_requested = true;
        app.updates_rt.manual_window_open = true;
        if let Some(ctx) = &app.updates_rt.repaint {
            ctx.request_repaint();
        }
        Ok(Value::Null)
    }
    #[cfg(target_arch = "wasm32")]
    {
        app.updates_rt.manual_window_open = true;
        Ok(Value::Null)
    }
}

pub(crate) fn tick(app: &mut FilmcraftApp, ctx: &egui::Context) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let rt = &mut app.updates_rt;
        rt.repaint = Some(ctx.clone());
        if rt.disabled {
            return;
        }
        if std::mem::take(&mut rt.check_requested) {
            rt.updater.check_now();
        } else if rt.startup_check {
            rt.updater.check_at_start();
        }
        rt.updater.tick(ctx);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (app, ctx);
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.updates_rt.disabled {
            return;
        }
        let ctx = &ui.ctx().clone();
        // The restart helper is scheduled before the app closes, so no update starts over unsaved work.
        let clean = !app.session.is_dirty();
        let rt = &mut app.updates_rt;
        let action = rt.updater.run(&mut rt.dialogs, clean);
        let status = rt.status_override.as_ref().unwrap_or_else(|| rt.updater.status());
        rt.manual_window_open = result_window_open(rt.manual_window_open, status, rt.check_requested);
        sync_check_dialog(rt);
        // Production's update dialogs stood their buttons at the end edge, the main one filled.
        craft::ui::runtime::env::with_env(
            ui,
            |overrides| {
                overrides.values.set(craft::ui::sections::DialogFooterLook::End);
            },
            |ui| rt.dialogs.run(ui),
        );
        if let Some(result) = rt.dialogs.take::<UpdateCheckDialog>() {
            match result.ok() {
                Some(CheckChoice::CheckAgain | CheckChoice::CheckNow) => rt.check_requested = true,
                // The next pass's `run` asks the window to close once nothing is unsaved.
                Some(CheckChoice::RestartToUpdate) => {
                    rt.updater.restart_to_update();
                    ctx.request_repaint();
                }
                // OK, Esc and the close box: a held status goes, else the updater's.
                _ => {
                    rt.manual_window_open = false;
                    if rt.status_override.take().is_none() {
                        rt.updater.dismiss_status();
                    }
                }
            }
        }
        // The dialogs' release-notes links go through `Cx::open_url` into the frame's open
        // requests, which `links::drain_open_requests` runs; only the updater's own action is
        // handed over here.
        match action {
            Action::OpenUrl(url) => crate::links::open(app, ctx, &url),
            Action::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    #[cfg(target_arch = "wasm32")]
    if app.updates_rt.manual_window_open {
        use craft::ui::contract::Bind;
        use craft::ui::dialog::Prompt;
        use craft::ui::sections::{DialogRole, FooterButton};

        let mut still_open = true;
        let shown = Prompt::new(tl!("FilmCraft Updates"), tl!("Update check is not supported in the web browser."))
            .automation_key("updates.unsupported")
            .opened(Bind::bound(&mut still_open))
            .answers([FooterButton::new(tl!("OK"), DialogRole::Accept)])
            .show(ui);
        if shown.picked.is_some() || shown.closed.is_some() || !still_open {
            app.updates_rt.manual_window_open = false;
        }
    }
}

/// Whether the check result dialog shows this frame. It answers Help ▸ Check for Updates until the
/// requested check ends, and it shows whenever the status is not idle: at the first start after an
/// update, the check at start leaves `Updated` or `InstallFailed`. A check that finds a release
/// leaves the status idle and the startup prompt takes over, so the dialog closes then.
#[cfg(not(target_arch = "wasm32"))]
fn result_window_open(open: bool, status: &Status, check_requested: bool) -> bool {
    !matches!(status, Status::Idle) || (open && check_requested)
}

/// Opens the check result dialog on the host while it should show and feeds it the updater's
/// status, or closes it once it should not.
#[cfg(not(target_arch = "wasm32"))]
fn sync_check_dialog(rt: &mut Runtime) {
    use craft::ui::dialog::StackDialog;
    if !rt.manual_window_open {
        if let Some(id) = rt.dialogs.get::<UpdateCheckDialog>().map(StackDialog::id) {
            rt.dialogs.close_by_id(id);
        }
        return;
    }
    let status = rt.status_override.clone().unwrap_or_else(|| rt.updater.status().clone());
    let generation = crate::i18n::generation();
    if let Some(dialog) = rt.dialogs.get_mut::<UpdateCheckDialog>() {
        // The dialog keeps its words as resolved text: after a language change, give the same dialog (status,
        // focus and all) new words.
        if rt.words_generation != generation {
            let old = std::mem::replace(dialog, UpdateCheckDialog::new(env!("CARGO_PKG_VERSION")));
            *dialog = old.words(update_words());
            rt.words_generation = generation;
        }
        dialog.set_status(status);
    } else {
        let mut dialog = UpdateCheckDialog::new(env!("CARGO_PKG_VERSION")).words(update_words());
        dialog.set_status(status);
        rt.dialogs.open(dialog);
        rt.words_generation = generation;
    }
}

/// Starts an update that waits for the app to exit. Called from `on_exit`; dropping the updater
/// does the same, and later calls do nothing.
pub(crate) fn exiting(app: &mut FilmcraftApp) {
    #[cfg(not(target_arch = "wasm32"))]
    app.updates_rt.updater.start_pending_update();
    #[cfg(target_arch = "wasm32")]
    let _ = app;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offers `release` and returns once its prompt is open. The updater reads the installed
    /// files for an offer on a thread of its own and does not wake the UI when it answers: each
    /// tick polls for the answer, so the test ticks until the prompt opens, and fails rather than
    /// waits forever if the answer never comes. A copy the launcher manages ignores the offer and
    /// fails the test.
    #[cfg(not(target_arch = "wasm32"))]
    fn offer_and_wait(updater: &mut Updater, release: craft::update::Release) {
        let ctx = egui::Context::default();
        updater.offer(release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !updater.prompt_open() {
            // `offer`, and the tick that takes the thread's answer, read the launcher's choice: a
            // managed copy opens no prompt, and no further answer would come.
            assert!(updater.managed().is_none(), "the launcher manages this copy, so it ignored the offer");
            assert!(std::time::Instant::now() < deadline, "the offer's inspection never answered");
            std::thread::sleep(std::time::Duration::from_millis(5));
            updater.tick(&ctx);
        }
    }

    /// The updater's messages go through the interface language and fill their placeholders; a text
    /// the catalog lacks stays English.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn translate_follows_the_interface_language() {
        let _english = crate::i18n::English::hold();
        crate::i18n::set_lang(&egui::Context::default(), crate::i18n::code_lang("de").unwrap());
        assert_eq!(translate("{panel} — coming in a later milestone", &[("panel", "Titel")]), "Titel – kommt in einem späteren Meilenstein");
        let missing = "The update could not be installed: {reason}";
        assert_eq!(translate(missing, &[("reason", "disk full")]), "The update could not be installed: disk full");
        assert!(update_texts().contains(&"Check for Updates…"));
    }

    /// The check result dialog's title and its up-to-date message in French come from the rows the
    /// catalog already has under other keys, with the dialog's own values filled in.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn up_to_date_dialog_is_french() {
        let _english = crate::i18n::English::hold();
        fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, out)),
                egui::Shape::Text(t) => out.push(t.galley.text().to_owned()),
                _ => {}
            }
        }
        crate::i18n::set_lang(&egui::Context::default(), crate::i18n::code_lang("fr").unwrap());
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let mut dialog = UpdateCheckDialog::new("1.2.3").words(update_words());
        dialog.set_status(Status::UpToDate);
        app.updates_rt.dialogs.open(dialog);
        crate::framework::install_headless(&ctx);
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let mut shown = Vec::new();
        for _ in 0..2 {
            crate::framework::before_input(&ctx, &mut app);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.updates_rt.dialogs.run(ui));
            output.textures_delta.clear();
            shown = Vec::new();
            output.shapes.iter().for_each(|clipped| texts(&clipped.shape, &mut shown));
        }
        assert!(shown.iter().any(|text| text == "Rechercher les mises à jour"), "title in French: {shown:?}");
        assert!(
            shown.iter().any(|text| text.contains("est actuellement la version la plus récente disponible") && text.contains("1.2.3")),
            "message in French: {shown:?}"
        );
        assert!(!shown.iter().any(|text| text.contains("is the newest version")), "no English left: {shown:?}");
    }

    /// A language change while the check dialog is open gives it the new language's words and keeps its status.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn open_check_dialog_follows_a_language_change() {
        let _english = crate::i18n::English::hold();
        let ctx = egui::Context::default();
        let mut rt = Runtime { manual_window_open: true, status_override: Some(Status::UpToDate), ..Runtime::default() };
        crate::i18n::set_lang(&ctx, crate::i18n::code_lang("fr").unwrap());
        sync_check_dialog(&mut rt);
        let french = rt.words_generation;
        crate::i18n::set_lang(&ctx, crate::i18n::code_lang("de").unwrap());
        sync_check_dialog(&mut rt);
        assert_ne!(rt.words_generation, french, "the words were resolved again");
        assert!(rt.dialogs.get::<UpdateCheckDialog>().is_some(), "same dialog stays open");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn startup_update_preference_skips_automatic_checks_but_keeps_the_manual_check() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let schema = app.session.execute("prefs.schema", serde_json::json!({"category": "general"})).unwrap();
        let fields = schema["categories"][0]["fields"].as_array().expect("General fields");
        let update = fields.iter().find(|field| field["key"] == "general.checkForUpdatesAtStartup").expect("startup update preference");
        assert_eq!(update["wired"], true, "the schema identifies the preference as implemented");
        app.set_startup_update_check(true);
        assert!(app.updates_rt.startup_check, "a desktop launch keeps the default check");
        app.session.execute("prefs.set", serde_json::json!({"key": "general.checkForUpdatesAtStartup", "value": false})).unwrap();
        let (called, calls) = mpsc::channel();
        app.updates_rt.updater = Updater::new(&crate::UPDATE_APP, env!("CARGO_PKG_VERSION")).with_source(Arc::new(move || {
            let _ = called.send(());
            Ok(None)
        }));
        app.set_startup_update_check(true);
        assert!(!app.updates_rt.startup_check, "the desktop startup path honors the saved preference");
        tick(&mut app, &ctx);
        assert_eq!(app.updates_rt.updater.status(), &Status::Idle);
        assert!(calls.try_recv().is_err(), "startup did not ask for a release");

        crate::menus::invoke(&mut app, &ctx, "app.checkForUpdates", serde_json::json!({})).unwrap();
        tick(&mut app, &ctx);
        calls.recv_timeout(Duration::from_secs(5)).expect("the manual request reached the updater");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn update_notes_link_reaches_the_desktop_host() {
        use craft::ui::runtime::open::OpenRequest;
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let url = "https://github.com/storytold/filmcraft/releases/tag/v99.0.0";
        offer_and_wait(
            &mut app.updates_rt.updater,
            craft::update::Release { tag: "v99.0.0".into(), version: craft::update::parse_version("99.0.0"), html_url: url.into(), ..Default::default() },
        );
        crate::framework::install_headless(&ctx);
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        let frame = |app: &mut FilmcraftApp, events| {
            crate::framework::before_input(&ctx, app);
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0))), events, ..Default::default() },
                |ui| show(app, ui),
            );
            output.textures_delta.clear();
            output
        };
        frame(&mut app, vec![]);
        let output = frame(&mut app, vec![]);
        let link = craft::update::stack_dialogs::UpdateWords::default().whats_new.as_str().to_owned();
        fn position(shape: &egui::Shape, link: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| position(shape, link)),
                egui::Shape::Text(t) if t.galley.text() == link => Some(t.pos + t.galley.rect.center().to_vec2()),
                _ => None,
            }
        }
        let at = output.shapes.iter().find_map(|shape| position(&shape.shape, &link)).expect("update notes link");
        frame(&mut app, vec![egui::Event::PointerMoved(at)]);
        // Each `frame` starts with `before_input`, which takes the previous frame's output and
        // drains it: the click's request is still unread right after its own frame, and no
        // later frame runs, so nothing is opened for real.
        frame(&mut app, vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        frame(&mut app, vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]);
        let opened: Vec<Option<String>> = craft::ui::runtime::frame::take_output(&ctx)
            .opened
            .into_iter()
            .map(|request| match request {
                OpenRequest::Url { url, .. } => Some(url),
                _ => None,
            })
            .collect();
        assert_eq!(opened, [Some(url.to_string())]);
    }

    /// Every status but Idle opens the result dialog by itself; Idle keeps it open only while a
    /// requested check is still queued.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn result_window_shows_every_status_but_idle() {
        let shown = [
            Status::Checking,
            Status::UpToDate,
            Status::Failed("offline".into()),
            Status::Installing,
            Status::Ready,
            Status::Managed,
            Status::Updated("1.2.3".into()),
            Status::InstallFailed("access denied".into()),
        ];
        for status in &shown {
            assert!(result_window_open(false, status, false), "{status:?} opens the dialog without a requested check");
        }
        assert!(!result_window_open(false, &Status::Idle, false));
        assert!(!result_window_open(true, &Status::Idle, false), "a check that found a release closes it");
        assert!(result_window_open(true, &Status::Idle, true), "a queued check keeps it open");
        assert!(!result_window_open(false, &Status::Idle, true), "a queued check does not open it");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod nightly_tests {
    /// A Nightly build is updated by ArtCraft Launcher: the stable updater must not run, and a
    /// manual check says so instead of offering a release from another channel.
    #[test]
    fn a_nightly_app_never_asks_the_stable_updater() {
        let mut app = crate::FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        app.set_startup_update_check(true);
        app.disable_updates();
        assert!(super::check(&mut app).unwrap_err().contains("ArtCraft Launcher"));
    }
}
