//! The window's theme, fonts and root environment, from the suite's accepted selection.
//!
//! The suite theme store is the one theme source: [`open_store`] opens it over the copy the app
//! saved in its preferences (`appearance.lastSuite`), [`save_accepted`] keeps that copy current,
//! and [`root_env`] turns the accepted selection into the window's [`RootEnv`]. The old appearance
//! preferences (`appearanceMode`, `darkTheme`, `lightTheme`, `accessibleContrast`) are read once,
//! as the seed of a store that holds no choice yet.

use std::sync::{Arc, LazyLock};

use craft::theme::{AppDefaults, AppSizes, ComponentSet, ContrastChoice, Mode, ModeChoice, MotionChoice, Rgba, Size, ThemeId, ThemePair};
use craft::theme_store::{Accepted, SelectionChange, StoreOptions, SuiteClient, SuiteDir, SuiteWatch};
use craft::ui::fonts::{EmbeddedFace, Family, FontRef, I18nScripts, SEMIBOLD, UiFonts};
use craft::ui::runtime::env::{RootEnv, SystemState};
use filmcraft_engine::settings::{AppearancePrefs, DEFAULT_HIGHLIGHT};
use serde::Deserialize as _;

use crate::FilmcraftApp;

/// FilmCraft's id in a theme's per-app pins (`apps.filmcraft`).
pub const APP_ID: &str = "filmcraft";

/// The suite theme FilmCraft's Darkest look pins: FilmCraft Dark.
const STUDIO: &str = "craft.studio";
/// The suite theme FilmCraft's Dark (Medium) and Light looks pin.
const PRO: &str = "craft.pro";

/// The egui family the medium-weight labels draw with.
const MEDIUM: &str = "medium";

/// The font stack's names of the app's own faces.
const INTER: &str = "inter";
const INTER_MEDIUM_FACE: &str = "inter-medium";
const INTER_SEMIBOLD_FACE: &str = "inter-semibold";
const JBMONO: &str = "jbmono";

/// The app's size overrides (`sizes.json`), parsed once; a bad file is logged and ignored
/// (`sizes_json_parses` fails CI on one).
static SIZES: LazyLock<Arc<AppSizes>> = LazyLock::new(|| Arc::new(AppSizes::parse_or_default(include_bytes!("sizes.json"))));

/// The craft-fonts faces this build embedded (empty without `CRAFT_FONTS_DIR`), as the font stack
/// takes them.
// PLAN: the sheet names `filmcraft_text::fonts::CRAFT` as `&[EmbeddedFace]`; the text crate has
// `CRAFT_FONTS: &[CraftFont]` (family, style, scripts, bytes), so the faces are mapped here.
static CRAFT_FACES: LazyLock<Vec<EmbeddedFace>> = LazyLock::new(|| {
    filmcraft_text::fonts::CRAFT_FONTS
        .iter()
        .map(|f| EmbeddedFace { family: f.family, style: f.style, scripts: f.scripts, index: 0, bytes: f.bytes, role: None })
        .collect()
});

/// A theme id of the crate's own constants; an id that does not parse is the suite default.
fn theme_id(id: &str) -> ThemeId {
    ThemeId::parse(id).unwrap_or_else(|_| ThemeId::suite_default())
}

/// What FilmCraft shows for every field the suite has not chosen: FilmCraft Dark in dark mode,
/// the light look in light mode, dark mode, the compact sizes and the creative component set (the
/// defaults of the old `darkTheme`, `lightTheme` and `appearanceMode`).
fn defaults() -> AppDefaults {
    AppDefaults {
        theme: ThemePair { light: theme_id(PRO), dark: theme_id(STUDIO) },
        mode: ModeChoice::Dark,
        size: Size::Compact,
        sizes: (**SIZES).clone(),
        set: ComponentSet::Creative,
    }
}

/// The root environment for the suite store's accepted selection, the system's appearance and the
/// saved highlight colour (`appearance.highlightColor`): the chosen fields over FilmCraft's
/// defaults, the theme of the mode shown (a `System` mode with no answer from the OS shows light,
/// as `RootEnv::resolved_for` resolves it), the highlight as the accent ([`accent`]), the app's
/// sizes, and held shortcut keys that repeat.
// PLAN: a library theme (an id no built-in has) also needs its definition from the client
// (`SuiteClient::theme`, then `RootEnv::library_theme`), which the caller holds (shell-w8).
pub fn root_env(selection: &Accepted, system: &SystemState, highlight: &str) -> RootEnv {
    let defaults = defaults();
    let chosen = selection.suite.with_defaults(&defaults);
    let mode = match chosen.mode {
        ModeChoice::Light => Mode::Light,
        ModeChoice::Dark => Mode::Dark,
        ModeChoice::System => system.appearance.mode.unwrap_or(Mode::Light),
    };
    let slot = chosen.theme.slot(mode);
    let theme = if slot.is_app_default() { defaults.theme.slot(mode).clone() } else { slot.clone() };
    let mut env = RootEnv::new().mode(chosen.mode).contrast(chosen.contrast).density(chosen.size).theme(theme).set(chosen.set).accent(accent(highlight));
    env.motion = chosen.motion;
    env.text_size = chosen.text_size;
    env.sizes = Arc::clone(&SIZES);
    env.shortcuts_repeat = true;
    env
}

/// The accent seed the saved highlight colour (`appearance.highlightColor`, `#rrggbb`) asks for:
/// `None` for the default highlight, which keeps the theme's own accent, and for a value that is
/// no colour.
pub fn accent(highlight: &str) -> Option<Rgba> {
    if highlight.eq_ignore_ascii_case(DEFAULT_HIGHLIGHT) {
        return None;
    }
    Rgba::from_hex(highlight)
}

/// The interface fonts for the interface language `ui_language` (a saved code such as `pt-br`):
/// Inter leads the proportional, medium and semibold families, JetBrains Mono the monospace one,
/// then the craft-fonts faces this build embedded, ordered for every offered language.
pub fn fonts<'a>(scripts: &'a I18nScripts, ui_language: &str) -> UiFonts<'a> {
    fonts_with(scripts, ui_language, &CRAFT_FACES)
}

/// [`fonts`] over the craft faces `craft`: the i18n trials install a stack with none, so a
/// language's refusal does not depend on how the build was made.
pub(crate) fn fonts_with<'a>(scripts: &'a I18nScripts, ui_language: &str, craft: &[EmbeddedFace]) -> UiFonts<'a> {
    use filmcraft_text::fonts::{INTER_MEDIUM, INTER_REGULAR, INTER_SEMIBOLD, JETBRAINS_MONO_REGULAR};
    let languages: Vec<&str> = crate::i18n::LANGUAGES.iter().map(|(code, _)| *code).collect();
    UiFonts::new(scripts)
        .app_face(INTER, egui::FontData::from_static(INTER_REGULAR), &[FontRef::proportional()])
        .app_face(INTER_MEDIUM_FACE, egui::FontData::from_static(INTER_MEDIUM), &[FontRef::named(MEDIUM)])
        .app_face(INTER_SEMIBOLD_FACE, egui::FontData::from_static(INTER_SEMIBOLD), &[FontRef::named(SEMIBOLD)])
        .app_face(JBMONO, egui::FontData::from_static(JETBRAINS_MONO_REGULAR), &[FontRef::monospace()])
        .family(Family::named(MEDIUM).weight(500))
        .family(Family::named(SEMIBOLD).weight(600))
        .craft_faces(craft)
        .languages(languages.as_slice())
        .ui_language(ui_language)
}

/// Whether the fonts installed in `ctx` (the craft faces and the system's) can draw the language
/// `code`: switching to a language they cannot draw is refused.
pub fn covers_language(ctx: &egui::Context, code: &str) -> bool {
    craft::ui::fonts::covers_language(ctx, code, true)
}

/// The Color Themes FilmCraft offers, in menu order: the `view.theme.<suffix>` command suffix, the
/// saved name (`appearance.darkTheme`, `appearance.lightTheme`, `appearance.favoriteThemes`) and the
/// English label. View ▸ Appearance and Settings ▸ Appearance list this table; [`theme_for`] gives
/// each name's suite theme and mode.
pub const COLOR_THEMES: [(&str, &str, &str); 3] = [("dark", "darkest", "Darkest"), ("medium", "dark", "Dark"), ("light", "light", "Light")];

/// The suite theme and mode a saved Color Theme name of [`COLOR_THEMES`] stands for; any other
/// value is the default Color Theme, `darkest`.
pub fn theme_for(saved: &str) -> (ThemeId, Mode) {
    match saved {
        "dark" => (theme_id(PRO), Mode::Dark),
        "light" => (theme_id(PRO), Mode::Light),
        _ => (theme_id(STUDIO), Mode::Dark),
    }
}

/// The selection the app saved (`appearance.lastSuite`); `Null` or a value that is no selection
/// reads as nothing accepted.
fn saved_accepted(saved: &serde_json::Value) -> Accepted {
    Accepted::deserialize(saved).unwrap_or_default()
}

/// Opens the suite theme store over the app's saved copy of its selection (`appearance.lastSuite`),
/// which it shows until the suite folder has been read. The store's worker repaints `ctx` when the
/// suite's selection changes, so a theme another suite app picks shows in an idle window too.
// PLAN: the seed of an empty store needs the old appearance prefs beside the saved copy, which this
// signature does not carry; `save_accepted` seeds it on the first frame the store has been read.
pub fn open_store(saved: &serde_json::Value, ctx: &egui::Context) -> SuiteClient {
    let options = StoreOptions::new(concat!("filmcraft ", env!("CARGO_PKG_VERSION"))).last_accepted(saved_accepted(saved));
    let ctx = ctx.clone();
    SuiteClient::new(SuiteWatch::open(&SuiteDir::resolve(false), options, move || ctx.request_repaint()))
}

/// The change that seeds a store with no choice from the old appearance prefs: `appearanceMode`
/// (`auto`, `light`, `dark`), the dark and light themes through [`theme_for`],
/// `accessibleContrast`, and `animations` off as reduced motion (on, the old default, leaves the
/// suite's default, which follows the OS).
fn seed_change(prefs: &AppearancePrefs) -> SelectionChange {
    let mode = match prefs.appearance_mode.as_str() {
        "auto" => ModeChoice::System,
        "light" => ModeChoice::Light,
        _ => ModeChoice::Dark,
    };
    let dark = match theme_for(&prefs.dark_theme) {
        (id, Mode::Dark) => id,
        _ => theme_id(STUDIO),
    };
    let light = match theme_for(&prefs.light_theme) {
        (id, Mode::Light) => id,
        _ => theme_id(PRO),
    };
    let contrast = if prefs.accessible_contrast { ContrastChoice::High } else { ContrastChoice::Standard };
    let change =
        SelectionChange::mode(mode).then(SelectionChange::theme_dark(dark)).then(SelectionChange::theme_light(light)).then(SelectionChange::contrast(contrast));
    if prefs.animations { change } else { change.then(SelectionChange::motion(MotionChoice::Reduced)) }
}

/// Writes the app's saved copy of the suite selection (`appearance.lastSuite`) when the store
/// accepted one it does not hold, and saves the preferences file itself: `prefs.set` refuses an
/// object slot. While neither the store nor the saved copy holds a choice, it seeds the store once
/// from the old appearance prefs; the seed's acceptance then fills the saved copy, which ends the
/// seeding. A failed seed is not sent again. Called once per frame, after the client is synced.
pub fn save_accepted(app: &mut FilmcraftApp) {
    let accepted = app.theme.accepted();
    let appearance = &app.session.prefs.appearance;
    if *accepted != saved_accepted(&appearance.last_suite) {
        match serde_json::to_value(accepted) {
            Ok(value) => app.session.prefs.appearance.last_suite = value,
            Err(e) => {
                log::warn!("the suite theme selection could not be saved: {e}");
                return;
            }
        }
        if let Some(path) = &app.session.prefs_path
            && let Err(e) = app.session.prefs.save(path)
        {
            log::warn!("the suite theme selection could not be saved: {e}");
        }
        return;
    }
    let client = &app.theme;
    let unseeded = appearance.last_suite.is_null() && accepted.suite.is_empty();
    if unseeded && client.selection_read() && !client.is_pending() && client.failure().is_none() {
        let change = seed_change(appearance);
        app.theme.change(change);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::theme::{AppId, Appearance, SuiteChoice, Tokens, builtins, relative_luminance, resolve_sized};
    use craft::ui::fonts::SystemFonts;
    use craft::ui::runtime::env::system_appearance;

    /// The system state of a context whose OS gives no answer.
    fn silent_system() -> SystemState {
        system_appearance(&egui::Context::default())
    }

    /// A selection of `theme` for `mode`, both chosen.
    fn chosen(theme: &str, mode: Mode) -> Accepted {
        let id = Some(theme_id(theme));
        let suite = match mode {
            Mode::Dark => SuiteChoice { theme_dark: id, mode: Some(ModeChoice::Dark), ..SuiteChoice::default() },
            Mode::Light => SuiteChoice { theme_light: id, mode: Some(ModeChoice::Light), ..SuiteChoice::default() },
        };
        Accepted { suite, ..Accepted::default() }
    }

    /// The tokens `env` resolves to with FilmCraft's pins, over the built-in its theme names.
    fn tokens(env: &RootEnv) -> Tokens {
        let resolved = env.resolved_for(silent_system().appearance);
        let theme = builtins().iter().find(|t| t.id == *env.theme_id()).expect("FilmCraft's themes are built-ins");
        let appearance = Appearance { mode: resolved.mode, contrast: resolved.contrast, size: env.density, text_size: env.text_size, reduced_motion: false };
        let app = AppId::parse(APP_ID).expect("a valid app id");
        resolve_sized(theme, appearance, Some(&app), &env.sizes).tokens
    }

    /// The three looks FilmCraft offers, as the app resolves them: FilmCraft Dark, Medium and Light.
    fn looks() -> [Tokens; 3] {
        let system = silent_system();
        [(STUDIO, Mode::Dark), (PRO, Mode::Dark), (PRO, Mode::Light)].map(|(theme, mode)| tokens(&root_env(&chosen(theme, mode), &system, DEFAULT_HIGHLIGHT)))
    }

    fn luminance(c: Rgba) -> f64 {
        relative_luminance(c)
    }

    #[test]
    fn light_theme_has_light_chrome_and_plot_surfaces() {
        let [darkest, medium, light] = looks();
        let surfaces = |t: &Tokens| {
            let (s, d) = (&t.color.surface, &t.color.data);
            [("panel", s.panel), ("chrome", s.chrome), ("well", s.sunken), ("control", s.control), ("canvas", s.canvas), ("plot", d.backdrop)]
        };
        let dark_pairs = surfaces(&darkest).into_iter().zip(surfaces(&medium));
        for ((name, light_surface), ((_, darkest_surface), (_, medium_surface))) in surfaces(&light).into_iter().zip(dark_pairs) {
            assert!(luminance(light_surface) > luminance(medium_surface), "{name} did not adapt to Light");
            assert!(luminance(light_surface) > luminance(darkest_surface), "{name} did not adapt to Light");
        }
        assert!(luminance(darkest.color.surface.panel) < luminance(medium.color.surface.panel), "FilmCraft Dark is darker than Medium");
        assert!(luminance(light.color.text.normal) < luminance(light.color.surface.sunken), "light ink is darker than its wells");
        assert!(luminance(light.color.overlay.handle_stroke) < luminance(light.color.data.backdrop), "a plot handle is darker than its plot");
    }

    /// Only a highlight of one's own replaces the theme's accent: the saved default, in any case, and
    /// a value that is no colour keep it.
    #[test]
    fn the_default_highlight_keeps_the_theme_accent() {
        assert_eq!(accent(DEFAULT_HIGHLIGHT), None, "the default highlight keeps the theme's own accent");
        assert_eq!(accent(&DEFAULT_HIGHLIGHT.to_uppercase()), None, "in any case");
        assert_eq!(accent("not a colour"), None);
        assert!(accent("#e0457b").is_some(), "a colour of one's own is an accent");
    }

    /// A build without craft-fonts still leads every family with FilmCraft's own faces.
    #[test]
    fn works_without_craft_fonts() {
        let stack = fonts_with(&I18nScripts, "en", &[]).system_fonts(SystemFonts::Off).stack();
        let leads = |family: FontRef| stack.chain(&family).first().cloned();
        assert_eq!(leads(FontRef::proportional()).as_deref(), Some(INTER));
        assert_eq!(leads(FontRef::named(MEDIUM)).as_deref(), Some(INTER_MEDIUM_FACE));
        assert_eq!(leads(FontRef::named(SEMIBOLD)).as_deref(), Some(INTER_SEMIBOLD_FACE));
        assert_eq!(leads(FontRef::monospace()).as_deref(), Some(JBMONO));
    }

    #[test]
    fn sizes_json_parses() {
        let sizes = AppSizes::parse(include_bytes!("sizes.json")).map_err(|e| e.0.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert!(sizes.as_ref().is_ok_and(|s| !s.is_empty()), "{sizes:?}");
    }

    #[test]
    fn a_saved_theme_name_maps_to_its_suite_theme_and_mode() {
        assert_eq!(theme_for("darkest"), (theme_id(STUDIO), Mode::Dark));
        assert_eq!(theme_for("dark"), (theme_id(PRO), Mode::Dark));
        assert_eq!(theme_for("light"), (theme_id(PRO), Mode::Light));
        let default = theme_for(&AppearancePrefs::default().color_theme);
        for unknown in ["", "medium", "Darkest", "light "] {
            assert_eq!(theme_for(unknown), default, "{unknown:?} falls back to the default");
        }
    }

    /// The saved copy reads back as the selection written, and a missing or damaged copy as nothing
    /// accepted, so an old preferences file opens the store with no choice.
    #[test]
    fn the_saved_copy_reads_back_as_the_accepted_selection() {
        let accepted = Accepted { revision: 4, library_revision: 2, ..chosen(PRO, Mode::Light) };
        let saved = serde_json::to_value(&accepted).expect("a selection serializes");
        assert_eq!(saved_accepted(&saved), accepted);
        for damaged in [serde_json::Value::Null, serde_json::json!("pro"), serde_json::json!({"suite": 3})] {
            assert_eq!(saved_accepted(&damaged), Accepted::default(), "{damaged}");
        }
    }
}
