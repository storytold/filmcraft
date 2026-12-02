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
//! ([`set_lang`]), through [`apply_language`], which refuses a language the installed fonts cannot
//! draw (`appearance::covers_language`).

use std::sync::{Arc, LazyLock};

use craft::i18n::{Embedded, I18n, Lang};
use craft::ui::fonts::I18nScripts;

/// The languages the interface offers, in menu order: English, then by each language's own name
/// (Latin, Cyrillic, then CJK names). The saved code (`general.interfaceLanguage`, `UiState::language`)
/// and the name shown in its own language; Edit ▸ Language and Settings ▸ Interface Language both
/// list this table.
pub const LANGUAGES: [(&str, &str); 17] = [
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
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("ja", "日本語"),
    ("zh-cn", "简体中文"),
    ("ko", "한국어"),
];

/// The catalogs, one per offered language other than English, as the app's column of craft-i18n's
/// embedded catalogs (no shared catalog yet).
pub static EMBEDDED: [(&str, &str, &str); 16] = [
    ("bs", "", include_str!("i18n/bs.tsv")),
    ("cs", "", include_str!("i18n/cs.tsv")),
    ("de", "", include_str!("i18n/de.tsv")),
    ("es", "", include_str!("i18n/es.tsv")),
    ("fr", "", include_str!("i18n/fr.tsv")),
    ("id", "", include_str!("i18n/id.tsv")),
    ("it", "", include_str!("i18n/it.tsv")),
    ("ja", "", include_str!("i18n/ja.tsv")),
    ("ko", "", include_str!("i18n/ko.tsv")),
    ("pl", "", include_str!("i18n/pl.tsv")),
    ("pt-br", "", include_str!("i18n/pt-br.tsv")),
    ("ru", "", include_str!("i18n/ru.tsv")),
    ("sv", "", include_str!("i18n/sv.tsv")),
    ("tr", "", include_str!("i18n/tr.tsv")),
    ("uk", "", include_str!("i18n/uk.tsv")),
    ("zh-cn", "", include_str!("i18n/zh-cn.tsv")),
];

/// The app's translations, built on first use; a locale craft-i18n cannot use is logged and its
/// strings show in English.
pub static I18N: LazyLock<Arc<I18n>> = LazyLock::new(|| {
    let offered: Vec<&str> = LANGUAGES.iter().map(|(code, _)| *code).filter(|code| *code != "en").collect();
    let embedded: &'static Embedded = &EMBEDDED;
    let (i18n, problems) = I18n::new(embedded, &offered);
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

/// Translates an English UI string into the language shown (the `tl!` macro, for literals).
// owed by audio-w7, audio-w8, audio-w9, audio-w10, audio-w11, dialogs-w3, dialogs-w4, dialogs-w5, dialogs-w7, dialogs-w8, dialogs-w9, effects-w9, effects-w12, effects-w13, effects-w14, effects-w15, export-w3, export-w4, export-w5, export-w6, graphics-w2, graphics-w3, graphics-w4, graphics-w5, monitors-w10, monitors-w11, monitors-w12, monitors-w14, monitors-w15, monitors-w16, panels-w7, panels-w9, platform-w7, project-w6, project-w7, project-w8, widgets-w5, widgets-w6: i18n::t; remove when its readers migrate to `I18N.t(lang(), ..)`
pub fn t(text: &str) -> &str {
    I18N.t(lang(), text)
}

/// Like [`t`], for an English string that needs a disambiguating `context`.
// owed by the readers of i18n::tr_ctx; remove when they migrate to `I18N.tc(lang(), ..)`
pub fn tr_ctx<'a>(context: &str, text: &'a str) -> &'a str {
    I18N.tc(lang(), context, text)
}

/// Fills `{name}` placeholders; unknown ones stay as written.
// owed by the readers of i18n::fmt; remove when they migrate to `craft::i18n::fmt`
pub fn fmt(template: &str, args: &[(&str, &str)]) -> String {
    craft::i18n::fmt(template, args)
}

/// Uppercases `text` for the language shown (Turkish-aware).
// owed by the readers of i18n::to_uppercase; remove when they migrate to `Folder::to_upper`
pub fn to_uppercase(text: &str) -> String {
    craft::i18n::Folder::new(code(lang())).to_upper(text)
}

/// Lowercases `text` for the language shown (Turkish-aware).
// owed by the readers of i18n::to_lowercase; remove when they migrate to the framework's folding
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
// owed by the readers of i18n::matches_query; remove when they migrate to `Folder::fold`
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

/// The language of a saved code of [`LANGUAGES`] (`en`, `pt-br`, `zh-cn`); `None` for any other
/// value, so no code beyond the table (the pseudo locale of debug builds) is ever shown.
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
        return system.iter().find_map(|tag| I18N.match_tag(tag).or_else(|| simplified_chinese(tag))).unwrap_or(Lang::EN);
    }
    code_lang(value).unwrap_or(Lang::EN)
}

/// Shows the interface in the language the saved preference `code` names ([`lang_for_pref`]): it
/// installs the interface fonts for that language and, when they cannot draw it, keeps English and
/// says so in the status line. The one place the language changes: at launch and at each change
/// (Edit ▸ Language, Settings, the control channel). `app.ui.language` gets the code shown.
pub fn apply_language(app: &mut crate::FilmcraftApp, ctx: &egui::Context, code: &str) {
    let wanted = lang_for_pref(code, &[]);
    let wanted_code = self::code(wanted);
    app.font_source.fonts(&I18nScripts, wanted_code).install(ctx);
    let shown = if crate::appearance::covers_language(ctx, wanted_code) {
        wanted
    } else {
        app.ui.status = refusal(wanted_code).into();
        Lang::EN
    };
    app.ui.language = self::code(shown).to_owned();
    set_lang(ctx, shown);
    crate::dock::retitle(&mut app.workspaces);
    crate::graphics_notice::retranslate(app, ctx);
}

/// The status line when the installed fonts cannot draw the language of `code`.
fn refusal(code: &str) -> &'static str {
    match code {
        "ja" => tl!("no Japanese font is installed on this system; the interface stays in English"),
        "zh-cn" => tl!("no Chinese font is installed on this system; the interface stays in English"),
        "ko" => tl!("no Korean font is installed on this system; the interface stays in English"),
        _ => tl!("the installed fonts cannot draw this language; the interface stays in English"),
    }
}

/// The Simplified Chinese catalog for a Chinese tag written in Simplified characters that names no
/// region the catalog's code has (`zh`, `zh-SG`, `zh-Hans`): craft-i18n would look for `zh-hans`,
/// and the saved code of the catalog is `zh-cn`. Traditional tags (`zh-TW`, `zh-Hant`) get none.
fn simplified_chinese(tag: &str) -> Option<Lang> {
    let primary = tag.split(['-', '_', '.', '@']).next().unwrap_or_default();
    let simplified = primary.eq_ignore_ascii_case("zh") && matches!(craft::i18n::han(tag), Some(craft::i18n::Han::Simplified));
    if simplified { code_lang("zh-cn") } else { None }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::English;
#[cfg(test)]
mod feature_name_tests {
    use super::{EMBEDDED, I18N, LANGUAGES, code_lang};

    #[test]
    fn renamed_feature_labels_have_translations_in_every_catalog() {
        for (code, _) in LANGUAGES.iter().filter(|(code, _)| *code != "en") {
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
        for (code, _, catalog) in &EMBEDDED {
            let rows = catalog.lines().filter(|line| !line.starts_with('#'));
            assert!(!rows.into_iter().any(|row| row.contains("Lumetri")), "{code}: old display mark");
        }
    }
}
