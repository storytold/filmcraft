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

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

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
// PLAN: the contract types this `LazyLock<I18n>`; the host keeps its catalogs as `Arc<I18n>`
// (`HostBuilder::i18n`), so the app holds the shared handle. Lookups (`I18N.t(..)`) read the same.
pub static I18N: LazyLock<Arc<I18n>> = LazyLock::new(|| {
    let offered: Vec<&str> = LANGUAGES.iter().map(|(code, _)| *code).filter(|code| *code != "en").collect();
    let embedded: &'static Embedded = &EMBEDDED;
    let (i18n, problems) = I18n::new(embedded, &offered);
    for problem in problems {
        log::warn!("translation catalogs: {problem}");
    }
    Arc::new(i18n)
});

/// The language the interface is drawn in. One value for the process: the interface is drawn on
/// one thread, and every window shows the same language.
static LANG: RwLock<Lang> = RwLock::new(Lang::EN);

/// Rises on each change of [`LANG`], so what is built from translated text (the menu bar) rebuilds
/// once per change instead of comparing the language each pass.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static TEST_LANGUAGE: std::cell::RefCell<Option<(Lang, u64)>> = const { std::cell::RefCell::new(None) };
}

/// Runs a test with an independent language and revision on its thread.
#[cfg(test)]
pub(crate) fn with_test_language<R>(run: impl FnOnce() -> R) -> R {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LANGUAGE.with(|state| *state.borrow_mut() = None);
        }
    }
    TEST_LANGUAGE.with(|state| *state.borrow_mut() = Some((Lang::EN, 0)));
    let _restore = Restore;
    run()
}

/// The language the interface is drawn in.
pub fn lang() -> Lang {
    #[cfg(test)]
    if let Some(lang) = TEST_LANGUAGE.with(|state| state.borrow().as_ref().map(|state| state.0)) {
        return lang;
    }
    *LANG.read().unwrap_or_else(PoisonError::into_inner)
}

/// Sets the language for drawing. Setting the language already shown changes nothing; a change
/// raises [`generation`]. The framework's words follow at the next [`install_lang`].
pub fn set_lang(lang: Lang) {
    #[cfg(test)]
    if TEST_LANGUAGE.with(|state| {
        let mut state = state.borrow_mut();
        if let Some((current, generation)) = state.as_mut() {
            if *current != lang {
                *current = lang;
                *generation += 1;
            }
            true
        } else {
            false
        }
    }) {
        return;
    }
    let mut current = LANG.write().unwrap_or_else(PoisonError::into_inner);
    if *current != lang {
        *current = lang;
        GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// Rises with every change of the interface language: an input of what caches translated text.
pub fn generation() -> u64 {
    #[cfg(test)]
    if let Some(generation) = TEST_LANGUAGE.with(|state| state.borrow().as_ref().map(|state| state.1)) {
        return generation;
    }
    GENERATION.load(Ordering::Acquire)
}

/// Re-installs the host installed in `ctx` in the interface language when it shows another, so
/// the framework's own words (dialogs, menus, pickers) follow [`set_lang`]. A context without a
/// host, or whose host already shows the language, is left as it is.
// PLAN: `set_lang(lang)` carries no context, so the host's `with_lang` is installed here; the
// frame calls it once per frame before drawing (shell-w8), where a same-language host costs one compare.
pub fn install_lang(ctx: &egui::Context) {
    let lang = lang();
    if let Some(host) = craft::host::Host::try_of_ctx(ctx)
        && host.lang() != lang
    {
        host.with_lang(lang).install(ctx);
    }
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
    // The stack installed so far covers every offered language's scripts, so the answer comes before
    // the stack is rebuilt with the wanted language leading.
    let shown = if crate::appearance::covers_language(ctx, wanted_code) {
        crate::appearance::fonts(&I18nScripts, wanted_code).install(ctx);
        wanted
    } else {
        app.ui.status = refusal(wanted_code).into();
        Lang::EN
    };
    app.ui.language = self::code(shown).to_owned();
    set_lang(shown);
    install_lang(ctx);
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

// owed by effects-w13, graphics-w6, dialogs-w9, platform-w7: i18n::Language (`set_current`, `tr`, the `Language::` match of apps/filmcraft/src/native_menu.rs); remove when its readers migrate
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Ja,
    Es,
    /// Persisted as `pt-br` (the blanket `rename_all` would produce `ptbr`).
    #[serde(rename = "pt-br")]
    PtBr,
    Uk,
    /// Simplified Chinese, persisted as `zh-cn`.
    #[serde(rename = "zh-cn")]
    ZhCn,
    De,
    Ru,
    Fr,
    Id,
    It,
    /// Bosnian, Latin script (Ijekavian); `bs-Cyrl` locales use it too.
    Bs,
    /// Korean; Hangul needs an installed system font (`appearance::covers_language`).
    Ko,
    /// Czech; Latin with háčky and čárky, covered by the bundled fonts.
    Cs,
    /// Polish.
    Pl,
    /// Swedish.
    Sv,
    Tr,
}

// owed by effects-w13, graphics-w6, dialogs-w9, platform-w7: i18n::Language; remove when its readers migrate
impl Language {
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "en" => Some(Self::En),
            "ja" => Some(Self::Ja),
            "es" => Some(Self::Es),
            "pt-br" => Some(Self::PtBr),
            "uk" => Some(Self::Uk),
            "zh-cn" => Some(Self::ZhCn),
            "de" => Some(Self::De),
            "ru" => Some(Self::Ru),
            "fr" => Some(Self::Fr),
            "id" => Some(Self::Id),
            "it" => Some(Self::It),
            "bs" => Some(Self::Bs),
            "ko" => Some(Self::Ko),
            "cs" => Some(Self::Cs),
            "pl" => Some(Self::Pl),
            "sv" => Some(Self::Sv),
            "tr" => Some(Self::Tr),
            _ => None,
        }
    }

    /// Stable code: the `general.interfaceLanguage` preference value (`Language::parse` reads it back).
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ja => "ja",
            Self::Es => "es",
            Self::PtBr => "pt-br",
            Self::Uk => "uk",
            Self::ZhCn => "zh-cn",
            Self::De => "de",
            Self::Ru => "ru",
            Self::Fr => "fr",
            Self::Id => "id",
            Self::It => "it",
            Self::Bs => "bs",
            Self::Ko => "ko",
            Self::Cs => "cs",
            Self::Pl => "pl",
            Self::Sv => "sv",
            Self::Tr => "tr",
        }
    }

    /// Translate an English UI string; unknown strings come back unchanged.
    pub fn tr(self, text: &str) -> &str {
        I18N.t(code_lang(self.code()).unwrap_or(Lang::EN), text)
    }
}

/// Set the language for drawing.
// owed by effects-w13, graphics-w6: i18n::set_current; remove when its readers migrate
pub fn set_current(lang: Language) {
    set_lang(code_lang(lang.code()).unwrap_or(Lang::EN));
}

/// Translate an English UI string into the current language (the `tl!` macro, for literals).
// owed by audio-w7, audio-w8, audio-w9, audio-w10, audio-w11, dialogs-w3, dialogs-w4, dialogs-w5, dialogs-w7, dialogs-w8, dialogs-w9, effects-w9, effects-w12, effects-w13, effects-w14, effects-w15, export-w3, export-w4, export-w5, export-w6, graphics-w2, graphics-w3, graphics-w4, graphics-w5, monitors-w10, monitors-w11, monitors-w12, monitors-w14, monitors-w15, monitors-w16, panels-w7, panels-w9, platform-w7, project-w4, project-w6, project-w7, project-w8, widgets-w5, widgets-w6: i18n::t; remove when its readers migrate
pub fn t(text: &str) -> &str {
    I18N.t(lang(), text)
}

// owed by effects-w13, export-w5, graphics-w2: i18n::matches_query; remove when its readers migrate
fn fold_query(s: &str) -> String {
    s.replace('İ', "i").replace('\u{0307}', "").to_lowercase()
}

// owed by effects-w13, export-w5, graphics-w2: i18n::matches_query; remove when its readers migrate
fn fold_turkish(s: &str) -> String {
    let normalized = s.replace("I\u{0307}", "i");
    let mapped: String = normalized
        .chars()
        .map(|c| match c {
            'İ' => 'i',
            'I' => 'ı',
            other => other,
        })
        .collect();
    mapped.replace('\u{0307}', "").to_lowercase()
}

/// Match a search query against both the source and the displayed label.
// owed by effects-w13, export-w5, graphics-w2: i18n::matches_query; remove when its readers migrate
pub fn matches_query(text: &str, query: &str) -> bool {
    let q = fold_query(query);
    if fold_query(text).contains(&q) || fold_query(t(text)).contains(&q) {
        return true;
    }
    let q_tr = fold_turkish(query);
    fold_turkish(t(text)).contains(&q_tr) || fold_turkish(text).contains(&q_tr)
}

/// Fill `{name}` placeholders. Unknown placeholders are left as written.
// owed by widgets-w6, platform-w7: i18n::fmt; remove when its readers migrate
pub fn fmt(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some((prefix, after)) = rest.split_once('{') {
        out.push_str(prefix);
        let Some((name, tail)) = after.split_once('}') else {
            out.push('{');
            out.push_str(after);
            return out;
        };
        if let Some((_, value)) = args.iter().find(|(key, _)| *key == name) {
            out.push_str(value);
        } else {
            out.push('{');
            out.push_str(name);
            out.push('}');
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

// owed by panels-w7: i18n::install_japanese_font (panels/text.rs); remove when its readers migrate
/// Text every Japanese interface font must cover (menus use kanji, hiragana and katakana).
const JAPANESE_SAMPLE: &str = "日本語ファイル編集あア";

/// Installed families preferred for Japanese interface text, best first (Gothic / sans-serif faces
/// read best at menu sizes). Any other installed face that covers `JAPANESE_SAMPLE` is used if
/// none of these is present.
// owed by panels-w7: i18n::install_japanese_font (panels/text.rs); remove when its readers migrate
const PREFERRED_JAPANESE: &[&str] = &[
    "Hiragino Sans",
    "Hiragino Kaku Gothic ProN",
    "Hiragino Kaku Gothic Pro",
    "Yu Gothic UI",
    "Yu Gothic",
    "Meiryo UI",
    "Meiryo",
    "Noto Sans CJK JP",
    "Noto Sans JP",
    "Source Han Sans JP",
    "Source Han Sans",
    "IPAexGothic",
    "IPAGothic",
    "TakaoGothic",
    "VL Gothic",
];

// owed by panels-w7: i18n::install_japanese_font (panels/text.rs); remove when its readers migrate
const JAPANESE_FONT: &str = "system-japanese";

/// A Japanese font already installed on this system, for the interface (none is bundled). Looked up
/// once per process: the system font folders are scanned on first use (name tables only), then the
/// chosen face's file is read. `None` on the web and on systems without a Japanese font.
// owed by panels-w7: i18n::install_japanese_font (panels/text.rs); remove when its readers migrate
pub fn system_japanese_font() -> Option<Arc<egui::FontData>> {
    static FONT: std::sync::OnceLock<Option<Arc<egui::FontData>>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        filmcraft_text::fonts::scan_system();
        let faces: Vec<_> = filmcraft_text::fonts::all_faces().into_iter().filter(|f| f.info.origin == "system" && !f.info.italic).collect();
        let covers = |f: &filmcraft_text::fonts::Face| f.covers_text(JAPANESE_SAMPLE);
        // within a family, the face closest to regular weight
        let by_weight = |f: &&Arc<filmcraft_text::fonts::Face>| f.info.weight.abs_diff(400);
        let preferred =
            PREFERRED_JAPANESE.iter().find_map(|name| faces.iter().filter(|f| f.info.family.eq_ignore_ascii_case(name) && covers(f)).min_by_key(by_weight));
        let face = preferred.or_else(|| faces.iter().filter(|f| covers(f)).min_by_key(by_weight))?;
        // kept for the life of the process (one font, read once) so installing it again after a
        // theme change shares the bytes instead of copying the whole file
        let bytes: &'static [u8] = Box::leak(face.data()?.into_boxed_slice());
        Some(Arc::new(egui::FontData::from_blob(Arc::new(bytes), face.info.index)))
    })
    .clone()
}

/// Whether the craft-fonts build input (empty unless built with `CRAFT_FONTS_DIR`) supplies a
/// Japanese interface font: some craft-fonts face covers `JAPANESE_SAMPLE`. `theme::install` adds
/// these faces to every font family, so nothing else needs installing (and no system scan runs).
// owed by panels-w7: i18n::install_japanese_font (panels/text.rs); remove when its readers migrate
pub fn craft_japanese_font() -> bool {
    filmcraft_text::fonts::craft_japanese().next().is_some()
        && filmcraft_text::fonts::all_faces()
            .iter()
            .any(|f| f.info.origin == filmcraft_text::fonts::CRAFT_ORIGIN && JAPANESE_SAMPLE.chars().all(|c| f.has_char(c)))
}

/// Japanese for the interface: true when built with the craft-fonts (already installed by
/// `theme::install`). Otherwise add the system's Japanese font as the last fallback of every theme font family, from the next
/// pass on. Returns false (and changes nothing) when no Japanese font is installed. Call it again
/// after `theme::install`, which replaces the font definitions.
// owed by panels-w7: i18n::install_japanese_font (panels/text.rs); remove when its readers migrate
pub fn install_japanese_font(ctx: &egui::Context) -> bool {
    if craft_japanese_font() {
        return true;
    }
    let Some(font) = system_japanese_font() else { return false };
    let families = crate::theme::font_families()
        .into_iter()
        .map(|family| egui::epaint::text::InsertFontFamily { family, priority: egui::epaint::text::FontPriority::Lowest })
        .collect();
    // queued for the next pass (works before the first frame); a no-op when already installed
    ctx.add_font(egui::epaint::text::FontInsert { name: JAPANESE_FONT.into(), data: (*font).clone(), families });
    true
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
