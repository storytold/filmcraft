//! Interface translations on craft-i18n. Strings in code stay English and are the lookup keys; one
//! catalog per language (`i18n/<code>.tsv`, format in the header of `es.tsv`) is embedded as the
//! app's catalog of that locale, and craft-i18n parses and looks them up at draw time.
//! Untranslated strings are shown in English, so coverage can grow incrementally. Command ids,
//! automation ids, preference values, the control channel, the CLI and MCP stay English (an
//! automation element's label is the text shown, so it follows the interface language).
//!
//! # Looking strings up
//! - `tl!` with a string literal: `I18N.t(lang(), ..)`, the UI string in the language the interface
//!   is drawn in. Use it for every label, button, heading, tooltip and hint; `cargo xtask
//!   i18n-report` lists the `tl!` literals each catalog lacks.
//! - `I18N.t(lang(), name)` for a string that is not a literal (a name from a registry or a list),
//!   `I18N.tc(lang(), context, text)` when one English word needs different translations.
//! - `craft::i18n::fmt` fills `{name}` placeholders after translating a template; translators may
//!   reorder them.
//!
//! The interface language is one process-wide value ([`lang`]), set only when it changes
//! ([`set_lang`]), through [`apply_language`], which uses English when the available fonts cannot
//! draw the requested language. Native builds offer Traditional Chinese (Taiwan), using the shared
//! font stack's regional glyph preference.

pub(crate) mod compact;

use std::sync::{Arc, LazyLock};

use craft::i18n::{Embedded, I18n, Lang};
use craft::ui::fonts::I18nScripts;

/// The languages the interface offers, in menu order: English, then by each language's own name
/// (Latin, Cyrillic, Devanagari, then CJK names). The saved code (`general.interfaceLanguage`, `UiState::language`)
/// and the name shown in its own language; Edit ▸ Language and Settings ▸ Interface Language both
/// list this table.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("id", "Bahasa Indonesia"),
    ("bs", "Bosanski"),
    ("cs", "Čeština"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
    ("it", "Italiano"),
    ("pl", "Polski"),
    ("pt-br", "Português (Brasil)"),
    ("sv", "Svenska"),
    ("tr", "Türkçe"),
    ("mn", "Монгол"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("hi", "हिन्दी"),
    ("ja", "日本語"),
    ("zh-cn", "简体中文"),
    #[cfg(not(target_arch = "wasm32"))]
    ("zh-tw", "繁體中文（台灣）"),
    ("ko", "한국어"),
];

/// The catalogs, one per offered language other than English, as the app's column of craft-i18n's
/// embedded catalogs (no shared catalog yet).
pub static EMBEDDED: &Embedded = &[
    ("bs", "", include_str!("i18n/bs.tsv")),
    ("cs", "", include_str!("i18n/cs.tsv")),
    ("de", "", include_str!("i18n/de.tsv")),
    ("es", "", include_str!("i18n/es.tsv")),
    ("fr", "", include_str!("i18n/fr.tsv")),
    ("hi", "", include_str!("i18n/hi.tsv")),
    ("id", "", include_str!("i18n/id.tsv")),
    ("it", "", include_str!("i18n/it.tsv")),
    ("ja", "", include_str!("i18n/ja.tsv")),
    ("ko", "", include_str!("i18n/ko.tsv")),
    ("mn", "", include_str!("i18n/mn.tsv")),
    ("pl", "", include_str!("i18n/pl.tsv")),
    ("pt-br", "", include_str!("i18n/pt-br.tsv")),
    ("ru", "", include_str!("i18n/ru.tsv")),
    ("sv", "", include_str!("i18n/sv.tsv")),
    ("tr", "", include_str!("i18n/tr.tsv")),
    ("uk", "", include_str!("i18n/uk.tsv")),
    ("zh-cn", "", include_str!("i18n/zh-cn.tsv")),
    #[cfg(not(target_arch = "wasm32"))]
    ("zh-tw", "", include_str!("i18n/zh-tw.tsv")),
];

/// The app's translations, built on first use; a locale craft-i18n cannot use is logged and its
/// strings show in English.
pub static I18N: LazyLock<Arc<I18n>> = LazyLock::new(|| {
    let offered: Vec<&str> = LANGUAGES.iter().map(|(code, _)| *code).filter(|code| *code != "en").collect();
    let (i18n, problems) = I18n::new(EMBEDDED, &offered);
    for problem in problems {
        log::warn!("translation catalogs: {problem}");
    }
    Arc::new(i18n)
});

thread_local! {
    /// The language the interface is drawn in, per thread: the interface is drawn on one thread, and a thread that
    /// switches language (a parallel test) does not change what another draws.
    static LANG: std::cell::Cell<Lang> = const { std::cell::Cell::new(Lang::EN) };
    /// Rises on each change of [`LANG`] on this thread, so what is built from translated text (the menu bar)
    /// rebuilds once per change instead of comparing the language each pass.
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The language the interface is drawn in.
pub fn lang() -> Lang {
    LANG.with(std::cell::Cell::get)
}

/// Sets the language for drawing. Setting the language already shown changes nothing; a change
/// raises [`generation`]. The host in `ctx` follows the selected language.
pub fn set_lang(ctx: &egui::Context, lang: Lang) {
    if LANG.with(std::cell::Cell::get) != lang {
        LANG.with(|current| current.set(lang));
        GENERATION.with(|generation| generation.set(generation.get() + 1));
    }
    if let Some(host) = craft::host::Host::try_of_ctx(ctx)
        && host.lang() != lang
    {
        host.with_lang(lang).install(ctx);
    }
}

/// Runs `f` with this thread's interface language English, then puts the language back: for what is built in
/// English whatever the interface shows (the shipped menu). The live app's language and the host's are untouched.
pub fn in_english<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(Lang);
    impl Drop for Restore {
        fn drop(&mut self) {
            LANG.with(|current| current.set(self.0));
        }
    }
    let _restore = Restore(LANG.with(|current| current.replace(Lang::EN)));
    f()
}

/// Translates an English UI string into the language shown (the `tl!` macro, for literals).
// Kept for readers not yet migrated: i18n::t; remove when they move to `I18N.t(lang(), ..)`
pub fn t(text: &str) -> &str {
    I18N.t(lang(), text)
}

/// Both the destination and the diagnostic can contain ": ". Use the original
/// arguments rather than splitting a formatted command response.
pub(crate) fn auto_save_error(failure: &filmcraft_engine::autosave::AutoSaveFailure) -> String {
    let Some(template) = I18N.get(lang(), "@msg", "auto-save to {path}: {error}") else {
        return failure.to_string();
    };
    fmt(template, &[("path", &failure.path.to_string_lossy()), ("error", &message(&failure.error))])
}

/// Translate messages for display only. Translate nested diagnostics, never a file, track,
/// workspace or other captured value that happens to read like an English message.
pub(crate) fn message(text: &str) -> String {
    I18N.message_with(lang(), text, &|_, key, value| (!matches!(key, "error" | "reason")).then(|| value.to_owned()))
}

/// Resolve the labels of hosted dialogs constructed outside a UI pass.
pub(crate) fn dialog_words<W: craft::i18n::WordSet>() -> W {
    W::english().localized_in(&craft::i18n::Words::from_i18n(Arc::clone(&I18N), lang()))
}

/// Like [`t`], for an English string that needs a disambiguating `context`.
// Kept for the readers of i18n::tr_ctx; remove when they migrate to `I18N.tc(lang(), ..)`
pub fn tr_ctx<'a>(context: &str, text: &'a str) -> &'a str {
    I18N.tc(lang(), context, text)
}

/// Fills `{name}` placeholders; unknown ones stay as written.
// Kept for the readers of i18n::fmt; remove when they migrate to `craft::i18n::fmt`
pub fn fmt(template: &str, args: &[(&str, &str)]) -> String {
    craft::i18n::fmt(template, args)
}

/// Uppercases `text` for the language shown (Turkish-aware).
// Kept for the readers of i18n::to_uppercase; remove when they migrate to `Folder::to_upper`
pub fn to_uppercase(text: &str) -> String {
    craft::i18n::Folder::new(code(lang())).to_upper(text)
}

/// Lowercases `text` for the language shown (Turkish-aware).
// Kept for the readers of i18n::to_lowercase; remove when they migrate to the framework's folding
pub fn to_lowercase(text: &str) -> String {
    if craft::i18n::Folder::new(code(lang())).turkic() {
        let mapped: String = text
            .replace("I\u{0307}", "i")
            .chars()
            .map(|c| match c {
                'İ' => 'i',
                'I' => 'ı',
                other => other,
            })
            .collect();
        mapped.to_lowercase()
    } else {
        text.to_lowercase()
    }
}

/// Matches a search query against both the source and the displayed label.
// Kept for the readers of i18n::matches_query; remove when they migrate to `Folder::fold`
pub fn matches_query(text: &str, query: &str) -> bool {
    fn fold_query(s: &str) -> String {
        s.replace('İ', "i").replace('\u{0307}', "").to_lowercase()
    }
    fn fold_turkish(s: &str) -> String {
        let mapped: String = s
            .replace("I\u{0307}", "i")
            .chars()
            .map(|c| match c {
                'İ' => 'i',
                'I' => 'ı',
                other => other,
            })
            .collect();
        mapped.replace('\u{0307}', "").to_lowercase()
    }
    let q = fold_query(query);
    if fold_query(text).contains(&q) || fold_query(t(text)).contains(&q) {
        return true;
    }
    let q_tr = fold_turkish(query);
    fold_turkish(t(text)).contains(&q_tr) || fold_turkish(text).contains(&q_tr)
}

/// Rises with every change of the interface language: an input of what caches translated text.
pub fn generation() -> u64 {
    GENERATION.with(std::cell::Cell::get)
}

/// The drawing language of a saved code in [`LANGUAGES`], if it has translations or is English.
/// Codes outside the table and offered languages without a catalog have no drawing language.
pub fn code_lang(code: &str) -> Option<Lang> {
    if !LANGUAGES.iter().any(|(c, _)| *c == code) {
        return None;
    }
    I18N.from_code(code)
}

/// The saved code of `lang` (`pt-br`), as `UiState::language` and `general.interfaceLanguage`
/// hold it.
pub fn code(lang: Lang) -> &'static str {
    let code = I18N.code(lang);
    LANGUAGES.iter().map(|(c, _)| *c).find(|c| *c == code).unwrap_or("en")
}

/// The BCP 47 tag of `lang` as the accessibility protocol spells it (`pt-BR`, `zh-CN`): the saved
/// code with its region subtag in capitals.
pub fn bcp47(lang: Lang) -> String {
    code(lang)
        .split('-')
        .enumerate()
        .map(|(i, part)| if i > 0 && part.len() == 2 { part.to_ascii_uppercase() } else { part.to_owned() })
        .collect::<Vec<_>>()
        .join("-")
}

/// The language a saved preference names: a code of [`LANGUAGES`], or `"system"` for the first of
/// the host's preferred locale tags `system` (most preferred first) the interface has, English if
/// none; with no tags given, the system's own (`I18n::system_lang`). Anything else is English.
pub fn lang_for_pref(value: &str, system: &[String]) -> Lang {
    if value == "system" {
        if system.is_empty() {
            return I18N.system_lang();
        }
        return system.iter().find_map(|tag| match_tag(tag)).unwrap_or(Lang::EN);
    }
    code_lang(value).unwrap_or(Lang::EN)
}

/// The host's preferred locale tags, most preferred first. Use the host's list when supplied,
/// otherwise read POSIX locale variables (`LANGUAGE`, then `LC_ALL`, `LC_MESSAGES` and `LANG`) or
/// the native language list. An empty list lets the framework read the browser's locale.
fn host_tags(hooks: &crate::HostHooks) -> Vec<String> {
    if let Some(tags) = hooks.system_languages.as_ref() {
        return tags();
    }
    #[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android"))))]
    {
        let var = |key: &str| std::env::var(key).ok();
        let mut tags: Vec<String> = var("LANGUAGE").map(|v| v.split(':').map(str::to_owned).collect()).unwrap_or_default();
        tags.extend(["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().filter_map(var));
        tags.retain(|tag| !tag.is_empty());
        tags
    }
    #[cfg(all(not(target_arch = "wasm32"), any(not(unix), target_vendor = "apple", target_os = "android")))]
    {
        sys_locale::get_locales().collect()
    }
    #[cfg(target_arch = "wasm32")]
    {
        Vec::new()
    }
}

/// The language the `system` preference shows: the first of the host's preferred tags the interface
/// has ([`lang_for_pref`], which also matches Chinese tags by script), or the
/// framework's reading of the system where the host gives no tags. Launch, a preference change and
/// Edit ▸ Language ▸ Automatic all resolve `system` here.
pub fn system_lang(hooks: &crate::HostHooks) -> Lang {
    let tags = host_tags(hooks);
    if tags.is_empty() { I18N.system_lang() } else { lang_for_pref("system", &tags) }
}

/// The language a saved preference `value` names: `system` resolved by [`system_lang`], a code of
/// [`LANGUAGES`] as itself, anything else English. An explicit language never looks at the host.
pub fn pref_lang(value: &str, hooks: &crate::HostHooks) -> Lang {
    if value == "system" { system_lang(hooks) } else { lang_for_pref(value, &[]) }
}

/// Shows the interface in the language the saved preference `code` names ([`pref_lang`]): it
/// installs the interface fonts for that language and, when they cannot draw it, keeps English and
/// says so in the status line. The one place the language changes: at launch and at each change
/// (Edit ▸ Language, Settings, the control channel). `app.ui.language` gets the code shown.
pub fn apply_language(app: &mut crate::FilmcraftApp, ctx: &egui::Context, code: &str) {
    let wanted = pref_lang(code, &app.hooks);
    let wanted_code = self::code(wanted);
    // A newer choice supersedes a web font still on its way (see `needs_web_font`).
    app.pending_web_font = None;
    if needs_web_font(app, wanted_code)
        && let Some(request) = app.hooks.request_language_font.as_mut()
    {
        // At launch only the framework's own fonts are installed. Put the app's English stack in
        // first, so a failed download leaves a complete stack. A later choice keeps the stack it has.
        if !app.fonts_ready {
            app.font_source.fonts(&I18nScripts, "en").install(ctx);
        }
        app.web_font_request_id = app.web_font_request_id.wrapping_add(1);
        let id = app.web_font_request_id;
        app.pending_web_font = Some(WebFontRequest { code: code.to_owned(), id });
        request(wanted_code, id);
        app.ui.status = tl!("Loading language font…").into();
        // The interface stays in the language it had until the font arrives (`complete_web_font`).
        // At launch `App::new` has already put the saved code in `ui.language`, so name the language
        // actually shown: `ui.language` always matches what is drawn.
        app.ui.language = self::code(lang()).to_owned();
        return;
    }
    let fonts = app.font_source.fonts(&I18nScripts, wanted_code);
    let covered = if wanted_code == "zh-tw" {
        let covered = covers_traditional_chinese(&fonts.stack());
        if covered {
            fonts.install(ctx);
        } else {
            app.font_source.fonts(&I18nScripts, "en").install(ctx);
        }
        covered
    } else {
        fonts.install(ctx);
        crate::appearance::covers_language(ctx, wanted_code)
    };
    let save_error = app.hindi_pref_save_error.take().filter(|_| wanted_code == "hi");
    if !covered {
        let reason = refusal(wanted_code);
        app.ui.status = match &save_error {
            Some(error) => format!("{error}. {reason}"),
            None => reason.into(),
        };
    }
    let (selected, shown) = if covered { (wanted_code, wanted) } else { ("en", Lang::EN) };
    app.ui.language = selected.to_owned();
    set_lang(ctx, shown);
    crate::dock::retitle(&mut app.workspaces);
    crate::panels::workspaces::refresh_edit(app, ctx, crate::panels::workspaces::Change::Language);
    crate::graphics_notice::retranslate(app, ctx);
}

/// A web font the host is fetching for the saved language code `code`, identified by `id` so a
/// late answer to an earlier request is ignored.
#[derive(Clone, Debug)]
pub(crate) struct WebFontRequest {
    pub(crate) code: String,
    pub(crate) id: u64,
}

/// Whether `code` (a language code of [`LANGUAGES`]) needs a font the host fetches on demand: the
/// web build embeds no Simplified Chinese face (its CJK faces are kept out of the served set), so
/// Chinese waits for the host's fetch unless the fonts already draw it. Japanese (embedded) and
/// Korean (served by `served_faces`) do not come through here.
pub(crate) fn needs_web_font(app: &crate::FilmcraftApp, code: &str) -> bool {
    code == "zh-cn" && app.hooks.request_language_font.is_some() && !app.font_source.has_web_chinese()
}

/// Whether a host font request for a language is pending (the interface has not changed yet).
pub(crate) fn web_font_pending(app: &crate::FilmcraftApp) -> bool {
    app.pending_web_font.is_some()
}

/// Chinese regional stacks share Han glyphs, so also probe glyphs used by the Taiwan interface.
fn covers_traditional_chinese(fonts: &craft::ui::fonts::Stack) -> bool {
    use craft::ui::fonts::{FontRef, Sample, missing_glyphs};
    let sample = Sample::new("zh-tw", "Taiwan interface", "繁體中文臺灣檔案編輯設定軌道匯入匯出");
    missing_glyphs(fonts, &FontRef::proportional(), [sample], true).is_empty()
}

/// The status line when the installed fonts cannot draw the language of `code`.
fn refusal(code: &str) -> &'static str {
    match code {
        "ja" => tl!("no Japanese font is installed on this system; the interface stays in English"),
        "zh-cn" => tl!("no Chinese font is installed on this system; the interface stays in English"),
        // The previous language may differ and the requested glyphs are unavailable. Use the fallback language.
        "zh-tw" => "No Traditional Chinese font is available; using English.",
        "ko" => tl!("no Korean font is installed on this system; the interface stays in English"),
        "hi" => tl!("no Hindi font is installed on this system; the interface stays in English"),
        _ => tl!("the installed fonts cannot draw this language; the interface stays in English"),
    }
}

/// Match Chinese tags by their script, including Traditional Chinese regions outside Taiwan.
fn match_tag(tag: &str) -> Option<Lang> {
    use craft::i18n::Han;
    let primary = tag.trim().split(['-', '_', '.', '@']).next().unwrap_or_default();
    if primary.eq_ignore_ascii_case("zh") {
        return match craft::i18n::han(tag) {
            Some(Han::Simplified) => code_lang("zh-cn"),
            Some(Han::Traditional | Han::HongKong) => code_lang("zh-tw"),
            _ => None,
        };
    }
    I18N.match_tag(tag)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::English;
#[cfg(test)]
mod feature_name_tests {
    use super::{EMBEDDED, I18N, code_lang};

    #[test]
    fn renamed_feature_labels_have_translations_in_every_catalog() {
        for (code, _, _) in EMBEDDED {
            let lang = code_lang(code).unwrap_or_else(|| panic!("{code} is offered"));
            for key in [
                "List Color Grading Presets",
                "Apply Color Grading Preset",
                "Color Grading Preset Thumbnails",
                "Toggle Color Grading Section",
                "Color Grading Section",
                "Read Video Scopes",
                "Color Grading",
                "Video Scopes",
                "Color Grading Presets",
                "Add Color Grading to clip",
                "For color management parameters, go to the Settings tab in the Color Grading panel.",
                "Ultra Key",
                "Warp Stabilizer",
                "Morph Cut",
                "Enable External Video Output",
            ] {
                assert!(I18N.get(lang, "", key).is_some_and(|text| !text.is_empty()), "{code}: missing {key}");
            }
        }
        for (code, _, catalog) in EMBEDDED {
            let rows = catalog.lines().filter(|line| !line.starts_with('#'));
            assert!(!rows.into_iter().any(|row| row.contains("Lumetri")), "{code}: old display mark");
        }
    }
}
