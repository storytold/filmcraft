use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use craft::i18n::Lang;
use craft::menu::{MenuBar, Node};
use craft::ui::fonts::I18nScripts;

use super::*;

/// The interface language is one value for the process: the trials that switch it, or that read
/// labels in English, take turns.
static SERIAL: Mutex<()> = Mutex::new(());

/// Holds the language for one trial, back in English when it ends.
pub(crate) struct English {
    _turn: MutexGuard<'static, ()>,
}

impl English {
    pub(crate) fn hold() -> English {
        let turn = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        set_lang(&egui::Context::default(), Lang::EN);
        English { _turn: turn }
    }
}

impl Drop for English {
    fn drop(&mut self) {
        set_lang(&egui::Context::default(), Lang::EN);
    }
}

/// Every embedded catalog, with its code and drawing language.
fn translated() -> impl Iterator<Item = (&'static str, Lang)> {
    EMBEDDED.iter().map(|(code, _, _)| (*code, code_lang(code).unwrap_or_else(|| panic!("{code} is offered"))))
}

/// The catalog text of `code`.
fn catalog_text(code: &str) -> &'static str {
    EMBEDDED.iter().find(|(c, _, _)| *c == code).map_or("", |(_, _, text)| *text)
}

/// The (context, source, translation) columns of a catalog's rows as written, escapes kept: for
/// listing and comparing rows; lookups go through `I18N`.
fn raw_rows(text: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    text.lines().filter(|line| !line.is_empty() && !line.starts_with('#')).filter_map(|line| {
        let mut columns = line.split('\t');
        Some((columns.next()?, columns.next()?, columns.next()?))
    })
}

#[test]
fn catalogs_are_well_formed() {
    let problems = I18N.check_all();
    assert!(problems.is_empty(), "{problems:#?}");
    let offered: Vec<&str> = LANGUAGES.iter().map(|(code, _)| *code).filter(|code| *code != "en").collect();
    let (_, unusable) = craft::i18n::I18n::new(EMBEDDED, &offered);
    assert!(unusable.is_empty(), "{unusable:#?}");
    assert_eq!(I18N.languages().len(), EMBEDDED.len() + 1, "every embedded catalog and English are usable");
}

/// A renamed feature label has to read differently from every other label in the same catalog:
/// before this, "Color Grading" and "Color Correction" both read "Farbkorrektur" in German and
/// "Цветокоррекция" in Russian, and two different features showed the same words.
#[test]
fn feature_labels_do_not_repeat_another_label() {
    for (code, lang) in translated() {
        for feature in ["Color Grading", "Video Scopes"] {
            let shown = I18N.t(lang, feature);
            assert_ne!(shown, feature, "{code}: {feature} is translated");
            for (_, source, translation) in raw_rows(catalog_text(code)) {
                if source == feature {
                    continue;
                }
                assert_ne!(translation, shown, "{code}: {feature} → {shown:?} repeats {source:?}");
            }
        }
    }
}

/// `tl!` and `tlf!` take plain string literals: the catalog scan (`tl_literals`) reads no other kind.
#[test]
fn tl_literals_are_plain_strings() {
    for (path, text) in sources() {
        assert!(!text.contains("tl!(r") && !text.contains("tlf!(r"), "{path}: use a plain string literal in tl! and tlf!");
    }
}

/// The menu bar's titles, submenu titles, headings and item labels, depth first.
fn menu_labels(bar: &MenuBar) -> Vec<String> {
    fn walk(nodes: &[Node], out: &mut Vec<String>) {
        for node in nodes {
            match node {
                Node::Item(item) => out.push(item.label.clone()),
                Node::Submenu { label, children, .. } => {
                    out.push(label.clone());
                    walk(children, out);
                }
                Node::Heading(label) => out.push(label.clone()),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for menu in &bar.menus {
        out.push(menu.title.clone());
        walk(&menu.children, &mut out);
    }
    out
}

/// Every string the interface translates: the menu bar's labels (built in English), `tl!`/`tlf!`
/// literals, and names translated through `I18N.t`. Call it holding [`English`].
fn interface_strings() -> Vec<String> {
    let app = crate::FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
    let mut out = Vec::new();
    for label in menu_labels(&crate::menu_model::build(&app)) {
        push(&mut out, &label);
    }
    for (_, text) in sources() {
        tl_literals(&text).iter().for_each(|lit| push(&mut out, lit));
    }
    dynamic_names().iter().for_each(|n| push(&mut out, n));
    out
}

/// The missing-translations report. It always passes: a string a catalog lacks shows in
/// English. `cargo xtask ci` runs it with `--nocapture` so the list shows in the gate log
/// (`cargo xtask i18n-report` runs it alone). Per language it lists the interface strings the
/// catalog lacks, then the catalog rows whose source the interface no longer has (renamed
/// or removed strings, or names this scan doesn't enumerate).
#[test]
fn missing_translations_report() {
    let strings = {
        let _english = English::hold();
        interface_strings()
    };
    println!("Missing translations ({} interface strings; each shows in English):", strings.len());
    for (code, lang) in translated() {
        let mut missing: Vec<&str> = strings.iter().map(String::as_str).filter(|s| I18N.get(lang, "", s).is_none()).collect();
        missing.sort_unstable();
        println!("{code}: {} missing", missing.len());
        for s in missing {
            println!("  {code}: {s:?}");
        }
        let unused: Vec<_> = raw_rows(catalog_text(code)).filter(|(_, source, _)| translatable(source) && !strings.iter().any(|s| s == source)).collect();
        if !unused.is_empty() {
            println!("{code}: {} entries without a source", unused.len());
            for (context, source, _) in unused {
                println!("  {code}: {context:?} {source:?}");
            }
        }
    }
}

/// A font provider that has no face for any character: a machine without CJK fonts.
fn no_system_faces() -> Arc<dyn egui::FontProvider> {
    Arc::new(|_: &egui::FallbackRequest<'_>| -> Option<egui::FontInsert> { None })
}

/// FilmCraft's own faces and no craft or system face for CJK.
fn without_cjk_source() -> crate::appearance::FontSource {
    crate::appearance::FontSource::with(&[], no_system_faces())
}

/// A context with the fonts of `source`.
fn installed(source: &crate::appearance::FontSource) -> egui::Context {
    let ctx = egui::Context::default();
    source.fonts(&I18nScripts, "en").install(&ctx);
    ctx
}

/// A context with FilmCraft's own faces and no craft or system face for CJK.
fn without_cjk() -> egui::Context {
    installed(&without_cjk_source())
}

/// A session whose interface language is English by choice, not the host's.
fn english_session() -> filmcraft_engine::Session {
    let mut session = filmcraft_engine::Session::default();
    session.prefs.general.interface_language = "en".into();
    session
}

/// A context with the fonts this build and machine have.
fn with_build_fonts() -> egui::Context {
    installed(&crate::appearance::FontSource::default())
}

/// Chinese is refused (the interface stays as it was, the preference too) when the installed fonts
/// cannot draw it, and a saved Chinese preference falls back to English; where the build's fonts
/// draw it, it switches and persists like the other languages.
#[test]
fn chinese_switches_and_persists_or_is_refused_without_a_font() {
    let _english = English::hold();
    let ctx = installed(&without_cjk_source());
    // English chosen, so the host's language (Spanish on a Spanish system) plays no part
    let mut app = App::new(english_session(), &ctx).with_font_source(without_cjk_source());
    assert!(!crate::appearance::covers_language(&ctx, "zh-cn"), "the premise: no face draws Chinese");
    let r = crate::menus::invoke(&mut app, &ctx, "app.language.chinese", serde_json::json!({}));
    assert!(r.is_err(), "{r:?}");
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
    assert_eq!(app.session.prefs.general.interface_language, "en", "the refused switch leaves the preference");
    app.session.execute("prefs.set", serde_json::json!({"key": "general.interfaceLanguage", "value": "zh-cn"})).unwrap();
    app.apply_prefs(&ctx);
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN), "a saved Chinese preference falls back to English");

    let ctx = with_build_fonts();
    if !crate::appearance::covers_language(&ctx, "zh-cn") {
        eprintln!("skipped the switch: no craft or system face draws Chinese here");
        return;
    }
    let mut app = App::new(filmcraft_engine::Session::default(), &ctx);
    assert_eq!(switch(&mut app, &ctx, "app.language.chinese"), serde_json::json!("zh-cn"));
    assert_eq!((app.ui.language.as_str(), lang()), ("zh-cn", code_lang("zh-cn").unwrap()));
    assert_eq!(app.session.prefs.general.interface_language, "zh-cn");
    assert_menu_checked(&app, "app.language.chinese");
    assert_restart_keeps(&app, "zh-cn");
    switch(&mut app, &ctx, "app.language.english");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn traditional_chinese_menu_and_preferences_report_the_same_font_fallback() {
    let _english = English::hold();
    let ctx = without_cjk();
    let mut app = App::new(english_session(), &ctx).with_font_source(without_cjk_source());
    for from_menu in [true, false] {
        switch(&mut app, &ctx, "app.language.spanish");
        assert_eq!(app.ui.language, "es");
        if from_menu {
            let result = crate::menus::invoke(&mut app, &ctx, "app.language.traditionalChinese", serde_json::json!({}));
            assert_eq!(result.unwrap_err(), "No Traditional Chinese font is available; using English.");
        } else {
            app.session.execute("prefs.set", serde_json::json!({"key": "general.interfaceLanguage", "value": "zh-tw"})).unwrap();
            app.apply_prefs(&ctx);
        }
        assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
        assert_eq!(app.session.prefs.general.interface_language, "zh-tw");
        assert_eq!(app.ui.status, "No Traditional Chinese font is available; using English.");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn traditional_chinese_startup_fallback_replaces_existing_fonts() {
    let _english = English::hold();
    let source = without_cjk_source();
    let ctx = egui::Context::default();
    let previous_family = egui::FontFamily::Name("previous-interface".into());
    let mut previous = egui::FontDefinitions::default();
    let proportional = previous.families[&egui::FontFamily::Proportional].clone();
    previous.families.insert(previous_family.clone(), proportional);
    ctx.set_fonts(previous);
    let families = |ctx: &egui::Context| {
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        ctx.fonts_mut(|fonts| fonts.definitions().families.clone())
    };
    assert!(families(&ctx).contains_key(&previous_family));
    let mut session = english_session();
    session.prefs.general.interface_language = "zh-tw".into();
    let mut app = App::new(session, &ctx).with_font_source(source.clone());
    assert_eq!(app.ui.language, "zh-tw");

    app.logic_inner(&ctx);

    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
    assert_eq!(app.ui.status, "No Traditional Chinese font is available; using English.");
    assert_eq!(families(&ctx), families(&installed(&source)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn traditional_chinese_switches_and_persists_when_the_fonts_can_draw_it() {
    let _english = English::hold();
    let source = crate::appearance::FontSource::default();
    if !covers_traditional_chinese(&source.fonts(&I18nScripts, "zh-tw").stack()) {
        eprintln!("skipped the switch: no craft or system face draws Traditional Chinese here");
        return;
    }
    let ctx = installed(&source);
    let mut app = App::new(english_session(), &ctx).with_font_source(source);
    assert_eq!(switch(&mut app, &ctx, "app.language.traditionalChinese"), serde_json::json!("zh-tw"));
    assert_eq!((app.ui.language.as_str(), lang()), ("zh-tw", code_lang("zh-tw").unwrap()));
    assert_eq!(app.session.prefs.general.interface_language, "zh-tw");
    assert_menu_checked(&app, "app.language.traditionalChinese");
    assert_restart_keeps(&app, "zh-tw");
    switch(&mut app, &ctx, "app.language.english");
}

/// Records the font requests the app makes through its host hook, as (language code, id).
fn record_font_requests(app: &mut App) -> std::rc::Rc<std::cell::RefCell<Vec<(String, u64)>>> {
    let requested = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = requested.clone();
    app.hooks.request_language_font = Some(Box::new(move |code, id| log.borrow_mut().push((code.to_owned(), id))));
    requested
}

/// The id of the newest recorded font request.
fn last_request_id(requested: &std::rc::Rc<std::cell::RefCell<Vec<(String, u64)>>>) -> u64 {
    requested.borrow().last().map(|r| r.1).expect("a font request was made")
}

/// The Simplified Chinese face craft-fonts built into this (native) test binary, when the build had
/// `CRAFT_FONTS_DIR`: the face the web build fetches instead.
fn craft_chinese_face() -> Option<Vec<u8>> {
    filmcraft_text::fonts::CRAFT_FONTS.iter().find(|f| f.family == "Noto Sans CJK SC" && f.style == "Regular").map(|f| f.bytes.to_vec())
}

/// Chinese on the web, where the face is not embedded: the first choice asks the host for it and
/// leaves the interface as it was; the fetched face switches and saves the language; a later
/// reinstall keeps the face and asks nothing more.
#[test]
fn a_web_chinese_font_is_requested_then_applies_and_survives_a_reinstall() {
    let _english = English::hold();
    let Some(face) = craft_chinese_face() else {
        eprintln!("skipped: no craft-fonts Simplified Chinese face in this build");
        return;
    };
    let ctx = installed(&without_cjk_source());
    let mut app = App::new(english_session(), &ctx).with_font_source(without_cjk_source());
    let requested = record_font_requests(&mut app);
    assert!(!crate::appearance::covers_language(&ctx, "zh-cn"), "the premise: no face draws Chinese");

    assert_eq!(switch(&mut app, &ctx, "app.language.chinese"), serde_json::json!({"loadingLanguage": "zh-cn"}));
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN), "the language waits for the font");
    assert_eq!(requested.borrow().len(), 1, "one request for the face");
    assert_eq!(requested.borrow()[0].0, "zh-cn");

    app.complete_web_font(&ctx, last_request_id(&requested), Ok(face));
    assert_eq!((app.ui.language.as_str(), lang()), ("zh-cn", code_lang("zh-cn").unwrap()));
    assert_eq!(app.session.prefs.general.interface_language, "zh-cn");
    assert_menu_checked(&app, "app.language.chinese");

    switch(&mut app, &ctx, "app.language.english");
    assert_eq!(switch(&mut app, &ctx, "app.language.chinese"), serde_json::json!("zh-cn"));
    assert_eq!(requested.borrow().len(), 1, "a fetched face is kept, not fetched again");
    switch(&mut app, &ctx, "app.language.english");
}

/// A fetch that fails, or a font that does not parse, keeps the language and says so;
/// a later choice supersedes a request still in flight, so its late answer changes nothing.
#[test]
fn a_failed_or_superseded_web_font_keeps_the_language() {
    let _english = English::hold();
    let ctx = installed(&without_cjk_source());
    let mut app = App::new(english_session(), &ctx).with_font_source(without_cjk_source());
    let requested = record_font_requests(&mut app);

    switch(&mut app, &ctx, "app.language.chinese");
    let unparsable = last_request_id(&requested);
    app.complete_web_font(&ctx, unparsable, Ok(b"not a font".to_vec()));
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
    assert!(app.ui.status.contains("language font"), "the failure is said: {}", app.ui.status);
    assert!(!app.font_source.has_web_chinese());

    switch(&mut app, &ctx, "app.language.chinese");
    let failed = last_request_id(&requested);
    assert_ne!(failed, unparsable, "a retry is a new request");
    app.complete_web_font(&ctx, failed, Err("download failed".into()));
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));

    switch(&mut app, &ctx, "app.language.chinese");
    let superseded = last_request_id(&requested);
    switch(&mut app, &ctx, "app.language.english");
    app.complete_web_font(&ctx, superseded, Ok(b"late".to_vec()));
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
    assert!(!app.font_source.has_web_chinese());
}

/// A saved Chinese preference asks for the face at launch, as the first choice does.
#[test]
fn a_saved_chinese_preference_requests_the_face_at_launch() {
    let _english = English::hold();
    let ctx = installed(&without_cjk_source());
    let mut session = english_session();
    session.prefs.general.interface_language = "zh-cn".into();
    let mut app = App::new(session, &ctx).with_font_source(without_cjk_source());
    let requested = record_font_requests(&mut app);

    app.logic_inner(&ctx);

    assert_eq!(requested.borrow().len(), 1, "one request for the face");
    assert_eq!(requested.borrow()[0].0, "zh-cn");
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
    assert!(app.ui.status.contains("Loading"), "the wait is shown: {}", app.ui.status);
}

/// A saved Chinese preference at launch, before the face arrives: the app's English stack is
/// installed while the download is pending, so the interface never draws with only the
/// framework's bare fonts (a failed download would leave them in place).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_saved_web_chinese_preference_installs_the_english_stack_while_the_face_downloads() {
    let _english = English::hold();
    let source = without_cjk_source();
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::default());
    let families = |ctx: &egui::Context| {
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        ctx.fonts_mut(|fonts| fonts.definitions().families.clone())
    };
    let mut session = english_session();
    session.prefs.general.interface_language = "zh-cn".into();
    let mut app = App::new(session, &ctx).with_font_source(source.clone());
    let requested = record_font_requests(&mut app);
    assert_ne!(families(&ctx), families(&installed(&source)), "the premise: the framework's bare fonts are not the app's");

    app.logic_inner(&ctx);

    assert_eq!(requested.borrow().len(), 1, "one request for the face");
    assert_eq!(families(&ctx), families(&installed(&source)), "the English stack is installed while the face is fetched");
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
}

/// The crate's sources (`src/**/*.rs`), each cut at its test module.
fn sources() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut dirs = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|e| e == "rs") && p.file_name().is_some_and(|n| n != "tests.rs") {
                // a Windows checkout with core.autocrlf has CRLF, which the `\n` below would not match
                let text = std::fs::read_to_string(&p).unwrap_or_default().replace("\r\n", "\n");
                let cut = text.find("#[cfg(test)]\nmod tests").unwrap_or(text.len());
                out.push((p.display().to_string(), text[..cut].to_string()));
            }
        }
    }
    out
}

/// The (unescaped) string literals passed to `tl!` and `tlf!` in a source file.
fn tl_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let next = ["tl!(", "tlf!("].into_iter().filter_map(|p| Some((rest.find(p)?, p.len()))).min();
        let Some((at, len)) = next else { break };
        rest = &rest[at + len..];
        let Some(after_quote) = rest.trim_start().strip_prefix('"') else { continue };
        rest = after_quote;
        let mut lit = String::new();
        let mut chars = rest.char_indices();
        let mut end = rest.len();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    end = i + 1;
                    break;
                }
                '\\' => match chars.next().map(|(_, e)| e) {
                    Some('n') => lit.push('\n'),
                    Some('t') => lit.push('\t'),
                    Some('u') => {
                        // \u{201c}
                        let hex: String = chars.by_ref().map(|(_, h)| h).take_while(|h| *h != '}').filter(|h| *h != '{').collect();
                        lit.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    Some(e) => lit.push(e),
                    None => {}
                },
                c => lit.push(c),
            }
        }
        rest = &rest[end..];
        out.push(lit);
    }
    out
}

/// Does `s` hold words to translate? Numbers with units ("1.25 kHz", "24 fps", "8 Bit", "100 IRE")
/// and the language names (always shown in their own language) don't.
fn translatable(s: &str) -> bool {
    const UNITS: [&str; 14] = ["Hz", "kHz", "dB", "oct", "fps", "IRE", "mm", "px", "ms", "s", "x", "Bit", "HLG", "PQ"];
    !LANGUAGES.iter().any(|(_, name)| *name == s) && s.split(|c: char| !c.is_alphabetic()).any(|w| !w.is_empty() && !UNITS.contains(&w))
}

fn push(out: &mut Vec<String>, s: &str) {
    if translatable(s) && !out.iter().any(|o| o == s) {
        out.push(s.to_string());
    }
}

fn settings_rows(list: &[filmcraft_engine::settings::Row], out: &mut Vec<String>) {
    use filmcraft_engine::settings::{Kind, Row};
    for r in list {
        match r {
            Row::Field(f) => {
                push(out, f.label);
                match f.kind {
                    Kind::Int { unit, .. } | Kind::Float { unit, .. } => push(out, unit),
                    Kind::Choice(opts) => opts.iter().for_each(|(_, l)| push(out, l)),
                    _ => {}
                }
            }
            Row::Group(title, inner) => {
                push(out, title);
                settings_rows(inner, out);
            }
            Row::Note(text) => push(out, text),
            Row::Button { label, .. } => push(out, label),
            Row::Custom(_) => {}
        }
    }
}

/// Names the interface shows through `I18N.t` rather than as `tl!` literals: registries and
/// schemas from the engine and the other crates, and the UI's own enums.
fn dynamic_names() -> Vec<String> {
    let mut out = Vec::new();
    for c in filmcraft_engine::settings::categories() {
        push(&mut out, c.title);
        settings_rows(c.rows, &mut out);
    }
    filmcraft_engine::settings::DURATION_UNITS.iter().for_each(|(_, l)| push(&mut out, l));
    for top in filmcraft_project::vtransition::EFFECT_TOP_FOLDERS {
        push(&mut out, filmcraft_project::vtransition::effect_folder_label(top));
    }
    for d in filmcraft_project::effect_defs() {
        push(&mut out, d.name);
        d.category.iter().for_each(|c| push(&mut out, c));
        for p in &d.params {
            push(&mut out, p.label);
            p.group.iter().for_each(|g| push(&mut out, g));
            if let filmcraft_project::ParamKind::Choice(opts) = p.kind {
                opts.iter().for_each(|o| push(&mut out, o));
            }
        }
    }
    crate::panels::timeline::CLIP_MENU.iter().flat_map(|g| g.iter()).for_each(|(l, _)| push(&mut out, l));
    crate::panels::timeline::EDIT_POINT_TYPES.iter().for_each(|(l, ..)| push(&mut out, l));
    crate::panels::project::NEW_ITEMS.iter().for_each(|(l, _)| push(&mut out, l));
    #[cfg(not(target_arch = "wasm32"))]
    crate::updates_ui::update_texts().into_iter().for_each(|t| push(&mut out, t));
    // section headers keyed by their English name (collapsed state), translated when drawn
    let sections = [
        // Color Grading
        "Basic Correction",
        "Creative",
        "Curves",
        "Color Wheels & Match",
        "HSL Secondary",
        "Vignette",
        // Properties
        "Transform",
        "Crop",
        // Essential Graphics
        "Layers",
        "Template Properties",
        "Responsive Design - Time",
        "Responsive Design - Position",
        "Align and Transform",
        "Text",
        "Shape",
        "Appearance",
    ];
    sections.iter().for_each(|s| push(&mut out, s));
    for p in filmcraft_render::lumetri_presets::presets() {
        push(&mut out, p.name);
        push(&mut out, p.folder);
        push(&mut out, p.description);
    }
    crate::dock::PanelKind::ALL.iter().for_each(|p| push(&mut out, p.title()));
    crate::dock::WORKSPACES.iter().for_each(|w| push(&mut out, w));
    filmcraft_project::Label::ALL.iter().for_each(|l| push(&mut out, l.name()));
    crate::panels::panel_state::SCOPE_PRESETS.iter().for_each(|p| push(&mut out, p.0));
    filmcraft_time::TimeDisplay::ALL.iter().for_each(|d| push(&mut out, d.label()));
    use filmcraft_engine::panels::Level;
    [Level::Info, Level::Warning, Level::Error].iter().for_each(|l| push(&mut out, l.label()));
    use filmcraft_scopes as sc;
    sc::ScopeKind::ALL.iter().for_each(|k| push(&mut out, k.label()));
    sc::WaveformType::ALL.iter().for_each(|k| push(&mut out, k.label()));
    sc::ParadeType::ALL.iter().for_each(|k| push(&mut out, k.label()));
    sc::ColorSpace::ALL.iter().for_each(|k| push(&mut out, k.label()));
    sc::Scale::ALL.iter().for_each(|k| push(&mut out, k.label()));
    sc::Brightness::ALL.iter().for_each(|k| push(&mut out, k.label()));
    [sc::Targets::Percent75, sc::Targets::Percent100].iter().for_each(|k| push(&mut out, k.label()));
    crate::state::PlaybackRes::ALL.iter().for_each(|r| push(&mut out, r.label()));
    crate::state::Tool::ALL.iter().for_each(|t| push(&mut out, t.label()));
    filmcraft_project::TimeInterpolation::ALL.iter().for_each(|m| push(&mut out, m.label()));
    filmcraft_project::CaptionFormat::ALL.iter().for_each(|f| push(&mut out, f.label()));
    filmcraft_project::MaskMode::ALL.iter().for_each(|m| push(&mut out, m.label()));
    use filmcraft_project::essential as es;
    for kind in es::AudioType::ALL {
        push(&mut out, kind.label());
        kind.sections().iter().for_each(|s| push(&mut out, s.label()));
    }
    es::EQ_PRESETS.iter().for_each(|p| push(&mut out, p.name));
    es::REVERB_PRESETS.iter().for_each(|p| push(&mut out, p.name));
    filmcraft_engine::essential_sound::presets(&filmcraft_engine::Session::default()).iter().for_each(|p| push(&mut out, &p.name));
    filmcraft_project::TrackMethod::ALL.iter().for_each(|m| push(&mut out, m.label()));
    filmcraft_project::AutomationMode::ALL.iter().for_each(|m| push(&mut out, m.label()));
    filmcraft_project::graphic_design::RollMode::ALL.iter().for_each(|m| push(&mut out, m.label()));
    filmcraft_project::InputMap::ALL.iter().for_each(|m| push(&mut out, m.label()));
    filmcraft_engine::panels::LOG_FIELDS.iter().for_each(|f| push(&mut out, f));
    filmcraft_engine::project_panel::BUILTIN_COLUMNS.iter().for_each(|c| push(&mut out, c));
    filmcraft_engine::project_panel::PROXY_WORDS.iter().for_each(|w| push(&mut out, w));
    filmcraft_project::find::COLUMNS.iter().for_each(|c| push(&mut out, c));
    filmcraft_project::FindOp::ALL.iter().for_each(|o| push(&mut out, o.label()));
    filmcraft_engine::media_browser::ALL_COLUMNS.iter().for_each(|c| push(&mut out, c));
    // export: presets, settings choices, ranges and pixel aspects
    use filmcraft_engine::export as ex;
    for p in ex::builtin_presets() {
        push(&mut out, &p.name);
        push(&mut out, &p.category);
        push(&mut out, &p.description);
    }
    ex::Format::ALL.iter().for_each(|f| push(&mut out, f.label()));
    ex::MxfVideoCodec::ALL.iter().for_each(|c| push(&mut out, c.label()));
    ex::Placement::ALL.iter().for_each(|p| push(&mut out, p.label()));
    [ex::FieldOrder::Progressive, ex::FieldOrder::UpperFirst, ex::FieldOrder::LowerFirst].iter().for_each(|f| push(&mut out, f.label()));
    [ex::BitrateMode::Cbr, ex::BitrateMode::Vbr1Pass, ex::BitrateMode::Vbr2Pass, ex::BitrateMode::Crf].iter().for_each(|m| push(&mut out, m.label()));
    [ex::H264Profile::Baseline, ex::H264Profile::Main, ex::H264Profile::High, ex::H264Profile::High10].iter().for_each(|p| push(&mut out, p.label()));
    crate::panels::export_mode::RANGES.iter().for_each(|(_, l)| push(&mut out, l));
    crate::panels::export_mode::PARS.iter().for_each(|(l, _)| push(&mut out, l));
    for template in filmcraft_project::gtemplate::builtin_templates() {
        push(&mut out, &template.name);
        push(&mut out, &template.category);
        push(&mut out, &template.description);
        template.controls.iter().for_each(|c| push(&mut out, &c.name));
    }
    // effect presets (Effects panel ▸ Presets)
    for p in filmcraft_engine::presets::builtin_presets() {
        push(&mut out, &p.name);
        push(&mut out, &p.description);
    }
    // every command (Keyboard Shortcuts dialog, History panel) and the shortcut contexts
    let app = crate::FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
    for c in app.session.shortcuts.commands() {
        push(&mut out, &c.label);
        push(&mut out, &c.category);
    }
    push(&mut out, filmcraft_engine::shortcuts::APPLICATION);
    filmcraft_engine::shortcuts::PANELS.iter().for_each(|p| push(&mut out, p));
    filmcraft_engine::shortcuts::PANELS.iter().for_each(|p| push(&mut out, filmcraft_engine::shortcuts::panel_label(p)));
    // metadata rows, item types and history entries of the demo project
    let mut s = filmcraft_engine::Session::default();
    let _ = s.execute("file.openDemoProject", serde_json::json!({}));
    for it in s.project.items.values() {
        push(&mut out, it.type_label());
        for f in filmcraft_engine::panels::metadata_fields(&s.project, it.id, String::from) {
            push(&mut out, f.section);
            push(&mut out, &f.name);
        }
    }
    // a clip's Dolby Vision caption, and every base layer name its label can show
    push(&mut out, filmcraft_engine::dolby_vision::CAPTION);
    for name in filmcraft_engine::dolby_vision::BaseLayer::NAMES {
        push(&mut out, name);
    }
    out
}

#[test]
fn tl_literals_are_found_and_unescaped() {
    let src = "a(tl!(\"Save\")); b(tl!(\"Say \\\"hi\\\"\\n\")); tl!(x); tlf!(\n    \"{n} file(s)\", n);";
    assert_eq!(tl_literals(src), ["Save", "Say \"hi\"\n", "{n} file(s)"]);
}

type App = crate::FilmcraftApp;

fn switch(app: &mut App, ctx: &egui::Context, cmd: &str) -> serde_json::Value {
    crate::menus::invoke(app, ctx, cmd, serde_json::json!({})).unwrap()
}

/// The saved UI state round-trips the language as its saved code.
fn assert_ui_persists(app: &App, code: &str) {
    let saved = serde_json::to_string(&app.ui).unwrap();
    assert!(saved.contains(&format!("\"language\":\"{code}\"")), "{saved}");
    let restored: crate::state::UiState = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored.language, code);
}

/// A restart with the saved prefs comes up in the language of `code`.
fn assert_restart_keeps(app: &App, code: &str) {
    let prefs = serde_json::to_string(&app.session.prefs).unwrap();
    let mut restarted = filmcraft_engine::Session::default();
    restarted.prefs = serde_json::from_str(&prefs).unwrap();
    assert_eq!(App::new(restarted, &egui::Context::default()).ui.language, code);
}

/// The language rows of the built menu bar, each by the app command id of its language
/// (`menus::LANGUAGE_IDS`): (command id, label, checked). The framework's rows run
/// `app.language` with the language's code; the Automatic row has no app id and is left out.
fn language_rows(app: &App) -> Vec<(String, String, Option<bool>)> {
    let bar = crate::menu_model::build(app);
    bar.items()
        .into_iter()
        .filter(|it| it.command.id == craft::menu::LANGUAGE_COMMAND)
        .filter_map(|it| {
            let code = it.command.params.get("lang")?.as_str()?;
            let (id, _) = crate::menus::LANGUAGE_IDS.iter().find(|(_, c)| c.eq_ignore_ascii_case(code))?;
            Some((id.to_string(), it.label.clone(), it.kind.checked()))
        })
        .collect()
}

/// Only `checked_id` is checked among the language menu items.
fn assert_only_checked(app: &App, checked_id: &str) {
    let rows = language_rows(app);
    assert!(!rows.is_empty(), "the menu lists the languages");
    for (id, _, checked) in rows {
        assert_eq!(checked, Some(id == checked_id), "{id}");
    }
}

fn assert_menu_checked(app: &App, id: &str) {
    assert!(language_rows(app).iter().any(|(row, _, checked)| row == id && *checked == Some(true)), "{id} is checked");
}

fn assert_labels(app: &App, labels: &[(&str, &str)]) {
    let bar = crate::menu_model::build(app);
    let items = bar.items();
    let languages = language_rows(app);
    for (id, want) in labels {
        let label = match languages.iter().find(|(row, _, _)| row == id) {
            Some((_, label, _)) => Some(label.as_str()),
            None => items.iter().find(|it| it.command.id == *id).map(|it| it.label.as_str()),
        };
        assert_eq!(label, Some(*want), "{id}");
    }
}

/// Switch through the menu command and check everything a language change touches.
/// `earlier` is a language name from an earlier step: it must still show in its own language.
fn switch_and_check(app: &mut App, ctx: &egui::Context, name: &str, code: &str, own_name: &str, earlier: Option<(&str, &str)>) {
    let result = switch(app, ctx, &format!("app.language.{name}"));
    assert_eq!(result, serde_json::json!(code));
    let lang = code_lang(code).unwrap();
    assert_eq!((app.ui.language.as_str(), super::lang()), (code, lang));
    assert_eq!(app.session.prefs.general.interface_language, code);
    assert_only_checked(app, &format!("app.language.{name}"));
    assert_labels(app, &[("file.saveAs", I18N.t(lang, "Save As…")), (&format!("app.language.{name}"), own_name)]);
    if let Some((id, label)) = earlier {
        assert_labels(app, &[(id, label)]);
    }
    assert_ui_persists(app, code);
    assert_restart_keeps(app, code);
}

#[test]
fn language_commands_switch_and_persist_without_a_document() {
    let _english = English::hold();
    let ctx = with_build_fonts();
    let mut app = App::new(filmcraft_engine::Session::default(), &ctx);
    // Japanese needs a face that draws it (see `japanese_needs_an_installed_font`); skip that step without one
    if crate::appearance::covers_language(&ctx, "ja") {
        switch(&mut app, &ctx, "app.language.japanese");
        assert_eq!(app.ui.language, "ja");
        assert_ui_persists(&app, "ja");
    }
    switch(&mut app, &ctx, "app.language.spanish");
    assert_eq!(app.ui.language, "es");
    assert_restart_keeps(&app, "es");
    assert_menu_checked(&app, "app.language.spanish");
    switch(&mut app, &ctx, "app.language.portuguese");
    assert_eq!(app.ui.language, "pt-br");
    assert_eq!(app.session.prefs.general.interface_language, "pt-br");
    assert_menu_checked(&app, "app.language.portuguese");
    for (name, code, own, earlier) in [
        ("ukrainian", "uk", "Українська", None),
        ("german", "de", "Deutsch", Some(("app.language.spanish", "Español"))),
        ("french", "fr", "Français", Some(("app.language.german", "Deutsch"))),
        ("indonesian", "id", "Bahasa Indonesia", Some(("app.language.french", "Français"))),
        ("italian", "it", "Italiano", Some(("app.language.indonesian", "Bahasa Indonesia"))),
        ("czech", "cs", "Čeština", Some(("app.language.italian", "Italiano"))),
        ("polish", "pl", "Polski", Some(("app.language.italian", "Italiano"))),
        ("swedish", "sv", "Svenska", Some(("app.language.italian", "Italiano"))),
        ("turkish", "tr", "Türkçe", Some(("app.language.italian", "Italiano"))),
        ("bosnian", "bs", "Bosanski", Some(("app.language.italian", "Italiano"))),
    ] {
        switch_and_check(&mut app, &ctx, name, code, own, earlier);
    }
    switch_and_check(&mut app, &ctx, "mongolian", "mn", "Монгол", Some(("app.language.bosnian", "Bosanski")));
    assert_labels(&app, &[("file.open", "Төсөл нээх…")]);
    switch(&mut app, &ctx, "app.language.english");
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
}

/// #218: the `system` preference (the default) resolves the host's preferred locale tags (most
/// preferred first) to the first language the interface offers, each offered code from a tag of its
/// own (Bosnian, Brazilian Portuguese and Simplified Chinese included), and an explicit choice
/// ignores the tags.
#[test]
fn system_language_preference_uses_the_host_languages() {
    let tags = |list: &[&str]| list.iter().map(|t| (*t).to_string()).collect::<Vec<_>>();
    let host_tag = |code: &str| match code {
        "en" => "en-US",
        "id" => "id_ID.UTF-8",
        "bs" => "bs-BA",
        "cs" => "cs-CZ",
        "de" => "de-AT",
        "es" => "es-419",
        "fr" => "fr_CA.UTF-8",
        "it" => "it-CH",
        "pl" => "pl-PL",
        "pt-br" => "pt-BR",
        "sv" => "sv-FI",
        "tr" => "tr_TR.UTF-8",
        "mn" => "mn-MN",
        "ru" => "ru-RU",
        "uk" => "uk-UA",
        "hi" => "hi_IN.UTF-8",
        "ja" => "ja-JP",
        "zh-cn" => "zh_CN.UTF-8",
        "zh-tw" => "zh_TW.UTF-8",
        "ko" => "ko-KR",
        other => panic!("no host tag for {other}"),
    };
    for (code, lang) in std::iter::once(("en", Lang::EN)).chain(translated()) {
        let tag = host_tag(code);
        assert_eq!(lang_for_pref("system", &tags(&[tag])), lang, "{tag} picks {code}");
        assert_eq!(super::code(lang_for_pref("system", &tags(&[tag]))), code, "and saves as {code}");
    }
    let es = code_lang("es").unwrap();
    assert_eq!(lang_for_pref("system", &tags(&["nl-NL", "es-ES"])), es, "the first tag the interface has");
    for simplified in ["zh", "zh-SG", "zh-Hans", "zh-Hans-CN", "ZH-cn"] {
        assert_eq!(lang_for_pref("system", &tags(&[simplified])), code_lang("zh-cn").unwrap(), "{simplified} is Simplified Chinese");
    }
    let traditional = code_lang("zh-tw");
    assert_eq!(traditional.is_some(), !cfg!(target_arch = "wasm32"));
    assert_eq!(lang_for_pref("zh-tw", &tags(&["es-ES"])), traditional.unwrap_or(Lang::EN));
    for tag in ["zh-TW", "zh_TW.UTF-8", "zh-HK", "zh-MO", "zh-Hant", "zh-Hant-TW", "zh-Hant-CN"] {
        assert_eq!(lang_for_pref("system", &tags(&[tag, "ja-JP"])), traditional.unwrap_or_else(|| code_lang("ja").unwrap()), "{tag}");
    }
    assert_eq!(lang_for_pref("system", &tags(&["nl-NL", "da-DK"])), Lang::EN, "none offered: English");
    assert_eq!(lang_for_pref("ja", &tags(&["es-ES"])), code_lang("ja").unwrap(), "an explicit language ignores the host's");
    assert_eq!(lang_for_pref("en", &tags(&["es-ES"])), Lang::EN);
    for unknown in ["xx", "pseudo", "pt", "zh", "ES"] {
        assert_eq!(lang_for_pref(unknown, &tags(&["es-ES"])), Lang::EN, "{unknown:?} is no offered code");
    }
}

/// Edit ▸ Language ▸ Automatic, a `system` preference and launch read the host's own tags through one
/// resolver, which takes a Simplified Chinese tag of no catalog region as the Simplified Chinese catalog
/// before it tries the next tag; an explicit language ignores the host's.
#[test]
fn the_system_language_comes_from_the_host_tags_everywhere() {
    let host = |tags: &'static [&'static str]| crate::HostHooks {
        system_languages: Some(Box::new(move || tags.iter().map(|t| (*t).to_owned()).collect())),
        ..Default::default()
    };
    let zh = code_lang("zh-cn").unwrap();
    assert_eq!(super::system_lang(&host(&["zh-SG", "ja-JP"])), zh, "zh-SG is Simplified Chinese before Japanese is tried");
    assert_eq!(super::pref_lang("system", &host(&["zh-Hans", "es-ES"])), zh);
    assert_eq!(super::pref_lang("ja", &host(&["es-ES"])), code_lang("ja").unwrap(), "an explicit language ignores the host's");

    let _english = English::hold();
    let ctx = with_build_fonts();
    let mut app = App::new(english_session(), &ctx);
    let fr = code_lang("fr").unwrap();
    let hi = code_lang("hi").unwrap();
    for hindi in ["hi", "hi-IN", "hi_IN.UTF-8"] {
        assert_eq!(lang_for_pref("system", &[hindi.into()]), hi);
        assert_eq!(lang_for_pref("system", &[hindi.into(), "fr-FR".into()]), hi);
        assert_eq!(lang_for_pref("system", &["fr-FR".into(), hindi.into()]), fr);
    }
    if !crate::appearance::covers_language(&ctx, "hi") {
        eprintln!("skipped Automatic in Hindi: no craft or system face draws Hindi here");
        return;
    }
    app.hooks = host(&["hi-IN", "fr-FR"]);
    let r = crate::menus::invoke(&mut app, &ctx, "app.language", serde_json::json!({"lang": "auto"}));
    assert_eq!(r.ok(), Some(serde_json::json!("hi")), "Automatic picks Hindi before French");
    assert_eq!((app.ui.language.as_str(), app.session.prefs.general.interface_language.as_str()), ("hi", "system"));
    crate::i18n::apply_language(&mut app, &ctx, "en");
    crate::i18n::apply_language(&mut app, &ctx, "system");
    assert_eq!(app.ui.language, "hi", "a `system` preference resolves the same way");
    switch(&mut app, &ctx, "app.language.english");
}

#[test]
fn hindi_requires_devanagari_and_switches_to_its_catalog() {
    let _english = English::hold();
    let source = without_cjk_source();
    let ctx = installed(&source);
    let mut app = App::new(english_session(), &ctx).with_font_source(source);
    let result = crate::menus::invoke(&mut app, &ctx, "app.language", serde_json::json!({"lang": "hi"}));
    assert!(result.unwrap_err().contains("no Hindi font is installed"));
    assert_eq!(app.session.prefs.general.interface_language, "en");

    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"x").unwrap();
    app.session.prefs_path = Some(blocker.join("preferences.json"));
    let result = crate::menus::invoke(&mut app, &ctx, "prefs.set", serde_json::json!({"key": "general.interfaceLanguage", "value": "hi"}));
    assert!(result.is_err());
    app.apply_prefs(&ctx);
    assert!(app.ui.status.starts_with("saving preferences:"));
    assert!(app.ui.status.contains("no Hindi font is installed"));
    assert_eq!(app.ui.language, "en");

    let ctx = with_build_fonts();
    if !crate::appearance::covers_language(&ctx, "hi") {
        eprintln!("skipped the switch: no craft or system face draws Hindi here");
        return;
    }
    let mut app = App::new(english_session(), &ctx);
    let result = crate::menus::invoke(&mut app, &ctx, "app.language", serde_json::json!({"lang": "hi"})).unwrap();
    assert_eq!(result, serde_json::json!("hi"));
    assert_eq!((app.ui.language.as_str(), lang()), ("hi", code_lang("hi").unwrap()));
    assert_eq!(app.session.prefs.general.interface_language, "hi");
    assert_ne!(t("Video Scopes"), "Video Scopes", "the interface draws from the Hindi catalog");
    assert!(menu_labels(&crate::menu_model::build(&app)).iter().any(|label| label == "हिन्दी"));

    app.ui.status = "Opened the project".into();
    app.apply_prefs(&ctx);
    assert_eq!(app.ui.status, "Opened the project");
}

#[test]
fn failed_hindi_preference_write_keeps_its_status() {
    let _english = English::hold();
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"x").unwrap();
    let params = serde_json::json!({"key": "general.interfaceLanguage", "value": "hi"});

    // Without a Hindi face, a write that failed and then succeeded leaves only the refusal.
    let source = without_cjk_source();
    let ctx = installed(&source);
    let mut app = App::new(english_session(), &ctx).with_font_source(source);
    app.session.prefs_path = Some(blocker.join("preferences.json"));
    assert!(crate::menus::invoke(&mut app, &ctx, "prefs.set", params.clone()).is_err());
    app.session.prefs_path = Some(dir.path().join("preferences.json"));
    assert!(crate::menus::invoke(&mut app, &ctx, "prefs.set", params.clone()).is_ok());
    app.apply_prefs(&ctx);
    assert_eq!(app.ui.status, "no Hindi font is installed on this system; the interface stays in English");

    let ctx = with_build_fonts();
    if !crate::appearance::covers_language(&ctx, "hi") {
        eprintln!("skipped: no craft or system face draws Hindi here");
        return;
    }
    let mut app = App::new(english_session(), &ctx);
    app.session.prefs_path = Some(blocker.join("preferences.json"));
    let result = crate::menus::invoke(&mut app, &ctx, "prefs.set", params);
    assert!(result.is_err(), "{result:?}");
    let status = app.ui.status.clone();
    assert!(status.starts_with("saving preferences:"), "{status}");
    app.apply_prefs(&ctx);
    assert_eq!(app.ui.language, "hi");
    assert_eq!(app.ui.status, status);

    let result = crate::menus::invoke(&mut app, &ctx, "app.language.hindi", serde_json::json!({})).unwrap();
    assert_eq!(result, serde_json::json!("hi"));
    // The status is drawn in Hindi now: compare with the translated template's text before `{e}`.
    let template = "The language changed but could not be saved: {e}";
    let saved_prefix = t(template).split("{e}").next().unwrap_or_default();
    assert_ne!(t(template), template, "the failed-save status has a Hindi translation");
    assert!(app.ui.status.starts_with(saved_prefix), "{}", app.ui.status);
}

/// Japanese is refused, and the interface stays English, while no installed face draws it (no
/// craft Japanese face, no system face); where the build's fonts draw it, it switches.
#[test]
fn japanese_needs_an_installed_font() {
    let _english = English::hold();
    let ctx = without_cjk();
    // the app installs the same fonts as the context, none of which draws Japanese, whatever this machine has
    let mut app = App::new(english_session(), &ctx).with_font_source(without_cjk_source());
    assert!(!crate::appearance::covers_language(&ctx, "ja"), "the premise: no face draws Japanese");
    let r = crate::menus::invoke(&mut app, &ctx, "app.language.japanese", serde_json::json!({}));
    assert!(r.is_err(), "{r:?}");
    assert_eq!((app.ui.language.as_str(), lang()), ("en", Lang::EN));
    assert_eq!(app.session.prefs.general.interface_language, "en", "the refused switch leaves the preference");

    let ctx = with_build_fonts();
    if !crate::appearance::covers_language(&ctx, "ja") {
        eprintln!("skipped the switch: no craft or system face draws Japanese here");
        return;
    }
    let mut app = App::new(english_session(), &ctx);
    let r = crate::menus::invoke(&mut app, &ctx, "app.language.japanese", serde_json::json!({}));
    assert_eq!(r.ok(), Some(serde_json::json!("ja")));
    assert_eq!((app.ui.language.as_str(), lang()), ("ja", code_lang("ja").unwrap()));
    switch(&mut app, &ctx, "app.language.english");
}

/// Every letter of each Latin and Cyrillic language FilmCraft offers, with its quotation marks,
/// even ones no catalog row uses yet. CJK languages need an installed face
/// (`japanese_needs_an_installed_font`, `chinese_switches_and_persists_or_is_refused_without_a_font`).
const ALPHABETS: [(&str, &str); 13] = [
    ("bs", "ČĆĐŠŽčćđšž„“”"),
    ("cs", "ÁČĎÉĚÍŇÓŘŠŤÚŮÝŽáčďéěíňóřšťúůýž„“‚‘’"),
    ("de", "ÄÖÜäöüß„“‚‘"),
    ("fr", "ÀÂÆÇÉÈÊËÎÏÔŒÙÛÜŸàâæçéèêëîïôœùûüÿ«»’"),
    ("id", ""),
    ("it", "ÀÈÉÌÍÎÒÓÙÚàèéìíîòóùú"),
    ("mn", "АБВГДЕЁЖЗИЙКЛМНОӨПРСТУҮФХЦЧШЩЪЫЬЭЮЯабвгдеёжзийклмноөпрстуүфхцчшщъыьэюя«»"),
    ("pl", "ĄĆĘŁŃÓŚŹŻąćęłńóśźż„”"),
    ("pt-br", "ÁÂÃÀÇÉÊÍÓÔÕÚÜáâãàçéêíóôõúü"),
    ("ru", "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдеёжзийклмнопрстуфхцчшщъыьэюя«»"),
    ("sv", "ÅÄÖÉÜåäöéü"),
    ("tr", "ABCÇDEFGĞHIİJKLMNOÖPRSŞTUÜVYZabcçdefgğhıijklmnoöprsştuüvyz"),
    ("uk", "АБВГҐДЕЄЖЗИІЇЙКЛМНОПРСТУФХЦЧШЩЬЮЯабвгґдеєжзиіїйклмнопрстуфхцчшщьюя"),
];

/// The non-ASCII characters among `text` that no face of `ctx` draws in some font family: the
/// glyph shares the replacement box of the noncharacter U+10FFFF. (`has_glyph` compares faces, so
/// it misses a face that serves both a letter and the replacement box.)
fn undrawn(ctx: &egui::Context, text: impl Iterator<Item = char>) -> Vec<(String, char)> {
    let chars: std::collections::BTreeSet<char> = text.filter(|ch| !ch.is_ascii()).collect();
    let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
    output.textures_delta.clear();
    let mut missing = Vec::new();
    ctx.fonts_mut(|fonts| {
        let families: Vec<egui::FontFamily> = fonts.definitions().families.keys().cloned().collect();
        for family in families {
            let font = egui::FontId::new(13.0, family.clone());
            let text: String = chars.iter().copied().chain(['\u{10ffff}']).collect();
            let galley = fonts.layout_no_wrap(text, font, egui::Color32::WHITE);
            let glyphs = &galley.rows[0].glyphs;
            assert_eq!(glyphs.len(), chars.len() + 1, "{family:?}");
            let replacement = glyphs[chars.len()].uv_rect;
            missing.extend(glyphs[..chars.len()].iter().filter(|g| g.uv_rect == replacement).map(|g| (format!("{family:?}"), g.chr)));
        }
    });
    missing
}

/// Each Latin and Cyrillic catalog draws with FilmCraft's own faces alone, no craft or system face:
/// its alphabet, its own name and every letter, quote, dash and ellipsis its rows use, in every
/// font family the interface installs.
#[test]
fn every_latin_and_cyrillic_catalog_renders_with_the_bundled_fonts() {
    let ctx = without_cjk();
    for (code, alphabet) in ALPHABETS {
        let name = LANGUAGES.iter().find(|(c, _)| *c == code).map(|(_, name)| *name);
        assert!(name.is_some(), "{code} is offered");
        let letters =
            raw_rows(catalog_text(code)).flat_map(|(_, _, translation)| translation.chars()).filter(|ch| ch.is_alphabetic() || "„“”‚‘’«»–—…".contains(*ch));
        let text: Vec<char> = alphabet.chars().chain(name.unwrap_or_default().chars()).chain(letters).collect();
        assert!(text.iter().any(|ch| !ch.is_ascii()), "{code}: the premise, letters beyond ASCII to draw");
        let missing = undrawn(&ctx, text.into_iter());
        assert!(missing.is_empty(), "{code}: {missing:?}");
    }
}

/// The language tag the accessibility tree gets is BCP 47 as the protocol spells it: the region in
/// capitals, every tag non-empty ASCII.
#[test]
fn accesskit_tags_use_protocol_spelling() {
    let tag = |code: &str| bcp47(code_lang(code).unwrap_or_else(|| panic!("{code} is offered")));
    assert_eq!(tag("en"), "en");
    assert_eq!(tag("pt-br"), "pt-BR");
    assert_eq!(tag("zh-cn"), "zh-CN");
    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(tag("zh-tw"), "zh-TW");
    for (code, _) in std::iter::once(("en", Lang::EN)).chain(translated()) {
        let t = tag(code);
        assert!(!t.is_empty() && t.is_ascii() && t.eq_ignore_ascii_case(code), "{code}: {t:?}");
    }
}

/// The language shown is the thread's: another thread (another trial) still draws in English.
#[test]
fn the_current_language_is_per_thread() {
    let _english = English::hold();
    let es = code_lang("es").unwrap_or_else(|| panic!("es is offered"));
    let Some((_, en, _)) = raw_rows(catalog_text("es")).find(|(ctx, en, es)| ctx.is_empty() && en != es && !en.contains('\\')) else {
        panic!("the Spanish catalog translates a row");
    };
    let shown = I18N.t(es, en).to_owned();
    assert_ne!(shown, en, "the premise: the row is translated");
    set_lang(&egui::Context::default(), es);
    assert_eq!((lang(), t(en)), (es, shown.as_str()));
    let source = en.to_owned();
    assert_eq!(std::thread::spawn(move || t(&source).to_owned()).join().ok().as_deref(), Some(en));
}

/// A search finds an item by its label in the language shown and by its English name, in every
/// language, and does not find it by another item's label.
#[test]
fn searches_match_translated_labels_and_english_names() {
    let _english = English::hold();
    let ctx = egui::Context::default();
    for (code, l) in std::iter::once(("en", Lang::EN)).chain(translated()) {
        set_lang(&ctx, l);
        let blur = to_lowercase(t("Gaussian Blur"));
        let selection = to_lowercase(t("Selection Tool"));
        assert!(matches_query("Gaussian Blur", &blur), "{code}: {blur}");
        assert!(matches_query("Gaussian Blur", "gaussian"), "{code}");
        assert!(matches_query("Selection Tool", &selection), "{code}: {selection}");
        assert!(!matches_query("Gaussian Blur", &selection), "{code}: {selection}");
    }
}

/// Turkish casing keeps the dotted and dotless i apart, and a search folds them either way.
#[test]
fn turkish_casing_and_search_folding() {
    let _english = English::hold();
    assert_eq!(to_uppercase("file"), "FILE");
    set_lang(&egui::Context::default(), code_lang("tr").unwrap_or_else(|| panic!("tr is offered")));
    assert_eq!(to_uppercase("i"), "İ");
    assert_eq!(to_uppercase("ı"), "I");
    assert_eq!(to_lowercase("İ"), "i");
    assert_eq!(to_lowercase("I"), "ı");
    assert_eq!(to_lowercase("I\u{0307}"), "i");
    for (text, query) in [
        ("Gaussian Blur", "gaussian"),
        ("Gaussian Blur", "GAUSSIAN"),
        ("Inceleme", "inceleme"),
        ("İnceleme", "inceleme"),
        ("inceleme", "İnceleme"),
        ("Işık", "ışık"),
        ("ışık", "IŞIK"),
    ] {
        assert!(matches_query(text, query), "{text} / {query}");
    }
}

/// Edit ▸ Language and Settings ▸ Interface Language offer the same languages in the same order.
#[test]
fn language_menu_and_settings_choices_are_in_the_same_order() {
    use filmcraft_engine::settings::{Kind, Row};
    fn choices(rows: &[Row], out: &mut Vec<String>) {
        for r in rows {
            match r {
                Row::Field(f) if f.key == "general.interfaceLanguage" => {
                    if let Kind::Choice(opts) = f.kind {
                        out.extend(opts.iter().filter(|(code, _)| *code != "system").map(|(code, _)| code.to_ascii_lowercase()));
                    }
                }
                Row::Group(_, inner) => choices(inner, out),
                _ => {}
            }
        }
    }
    let _english = English::hold();
    let mut settings = Vec::new();
    for c in filmcraft_engine::settings::categories() {
        choices(c.rows, &mut settings);
    }
    let ctx = without_cjk();
    let app = App::new(filmcraft_engine::Session::default(), &ctx);
    let menu: Vec<String> = crate::menu_model::build(&app)
        .items()
        .into_iter()
        .filter(|it| it.command.id == craft::menu::LANGUAGE_COMMAND)
        .filter_map(|it| Some(it.command.params.get("lang")?.as_str()?.to_ascii_lowercase()))
        // the Automatic row is Settings' "system", which the comparison leaves out on both sides
        .filter(|code| code != "auto")
        .collect();
    assert!(settings.len() > 1, "{settings:?}");
    assert_eq!(menu, settings);
}

// Check presentation values, never compatibility ids, saved keys or user-supplied text.
// Ultra Key, Warp Stabilizer and Morph Cut are not retired: they stay the shipped labels until
// RFC-0029 decides the trademark names.
fn retired_feature_label(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    ["lumetri", "mercury transmit"].into_iter().find(|retired| {
        lower.match_indices(retired).any(|(start, _)| !retired.is_ascii() || lower[..start].chars().next_back().is_none_or(|c| !c.is_alphanumeric()))
    })
}

#[test]
fn retired_feature_labels_stay_out_of_visible_and_translated_names() {
    let source_labels = {
        let _english = English::hold();
        interface_strings()
    };
    for label in &source_labels {
        assert_eq!(retired_feature_label(label), None, "English display label: {label}");
    }
    for (code, lang) in translated() {
        for label in &source_labels {
            let shown = I18N.t(lang, label);
            assert_eq!(retired_feature_label(shown), None, "{code}: {label} → {shown}");
        }
        for (_, source, translation) in raw_rows(catalog_text(code)) {
            assert_eq!(retired_feature_label(translation), None, "{code}: {source} → {translation}");
        }
        // Naming guards must not replace the documented English fallback or alter user text.
        assert_eq!(I18N.t(lang, "A future descriptive feature"), "A future descriptive feature");
    }
}

#[test]
fn a_built_in_workspace_shows_its_translated_title_and_keeps_its_id_and_name() {
    let _english = English::hold();
    let ja = code_lang("ja").expect("Japanese is offered");
    set_lang(&egui::Context::default(), ja);
    let mut set = crate::dock::WorkspacePrefs::default().into_set(&crate::dock::builtin_set());
    let editing = set.find("editing").expect("Editing is built in");
    assert_eq!(editing.title(), I18N.t(ja, "Editing"));
    assert_ne!(editing.title(), editing.name, "the title is translated");
    assert_eq!(editing.name, "Editing", "the name stays the English one saved files and lookups use");
    // selected by its id, or its English name, whatever the language shown
    let id = crate::dock::workspace_id(&set, "Assembly").expect("Assembly is found by its name");
    assert_eq!(crate::dock::workspace_id(&set, &id), Some(id.clone()));
    assert_eq!(crate::dock::find(&set, &id).as_deref(), Some("Assembly"));
    assert_eq!(set.find(&id).map(|w| w.title()), Some(I18N.t(ja, "Assembly")));
    // back in English, the built-ins are retitled
    set_lang(&egui::Context::default(), Lang::EN);
    crate::dock::retitle(&mut set);
    assert!(set.builtin.iter().all(|w| w.title() == w.name), "English shows the names");
}

#[test]
fn display_guard_catches_retired_marks_without_banning_descriptive_terms() {
    for label in ["LUMETRI Color", "Enable Mercury Transmit", "Mercury Transmit"] {
        assert!(retired_feature_label(label).is_some(), "{label}");
    }
    for label in [
        "Color Grading",
        "Video Scopes",
        "Ultra Key",
        "Warp Stabilizer",
        "Morph Cut",
        "ウルトラキー",
        "Enable External Video Output",
        "Volumetric Rays",
        "Volumetrijske zrake",
    ] {
        assert_eq!(retired_feature_label(label), None, "{label}");
    }
}

#[test]
fn mongolian_messages_preserve_names_and_translate_nested_errors() {
    let _turn = English::hold();
    set_lang(&egui::Context::default(), code_lang("mn").unwrap());
    assert_eq!(message("Exported frame to Saved"), "Кадрыг Saved руу экспортоллоо.");
    assert_eq!(message("Exported frame to /tmp/Өглөө 1.png"), "Кадрыг /tmp/Өглөө 1.png руу экспортоллоо.");
    assert_eq!(
        message("command `edit.undo` is not available right now: nothing to undo"),
        "`edit.undo` командыг одоо ажиллуулах боломжгүй. Буцаах үйлдэл алга."
    );
    for (n, noun) in [(1, "file"), (12, "files")] {
        assert_eq!(message(&format!("Deleted {n} render {noun}")), format!("Боловсруулсан {n} файлыг устгалаа."));
    }
    assert_eq!(message("Rendering segment 2 of 5"), "Нийт 5 хэсгээс 2 дахь хэсгийг боловсруулж байна");
    assert_eq!(message("FFmpeg: E1234"), "FFmpeg: E1234");
}

#[test]
fn mongolian_find_matches_display_and_original_values() {
    use serde_json::json;
    let _turn = English::hold();
    let ctx = egui::Context::default();
    let mut s = english_session();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let mut app = App::new(s, &ctx);
    set_lang(&ctx, code_lang("mn").unwrap());
    let s = &mut app.session;
    for (column, original, shown) in
        [("Frame Rate", "23.976 fps", "23.976 кадр/с"), ("Audio Info", "48000 Hz - 2 ch", "48000 Гц · 2 суваг"), ("Media Type", "Sequence", "Эвлүүлэг")]
    {
        let find = |text: &str| json!({"column":column,"text":text});
        let en = s.execute("edit.find", find(original)).unwrap();
        let mn = s.execute("edit.find", find(shown)).unwrap();
        assert_eq!(mn["items"], en["items"]);
        assert_eq!(s.execute("edit.findNext", json!({})).unwrap()["items"], en["items"]);
        let exact = s.execute("edit.find", json!({"column":column,"operator":"matches","text":shown})).unwrap();
        assert_eq!(exact["items"], en["items"]);
        let exact_en = s.execute("edit.find", json!({"column":column,"operator":"matches","text":original})).unwrap();
        assert_eq!(exact_en["items"], en["items"]);
    }
    let both = json!({"matchAll":true,"rows":[{"column":"All","text":"Гц · 2 суваг"},{"column":"Frame Rate","text":"fps"}]});
    let found = s.execute("edit.find", both.clone()).unwrap();
    let bin = s.execute("file.newSearchBin", both).unwrap();
    assert_eq!(bin["items"], found["items"]);
    let excluded = s.execute("edit.find", json!({"column":"All","operator":"doesNotContain","text":"Гц · 2 суваг"})).unwrap();
    assert!(found["items"].as_array().unwrap().iter().all(|id| !excluded["items"].as_array().unwrap().contains(id)));
    assert!(s.execute("edit.find", json!({"column":"Frame Rate","text":"КАДР/С","caseSensitive":true})).is_err());
    assert!(s.execute("edit.find", json!({"column":"Name","text":"кадр/с"})).is_err());
    for reader in ["en", "fr"] {
        set_lang(&ctx, code_lang(reader).unwrap());
        let reopened = s.execute("project.searchBinItems", json!({"bin":bin["bin"]})).unwrap();
        assert_eq!(reopened["items"], found["items"]);
    }
}

#[test]
fn autosave_path_with_colons_is_preserved() {
    let _turn = English::hold();
    let path = "/tmp/edit: take: 2";
    let error = "permission denied: read only";
    let english = format!("auto-save to {path}: {error}");
    let failure = filmcraft_engine::autosave::AutoSaveFailure { path: path.into(), error: error.into() };
    assert_eq!(auto_save_error(&failure), english);
    set_lang(&egui::Context::default(), code_lang("mn").unwrap());
    let shown = auto_save_error(&failure);
    assert!(shown.starts_with(path) && shown.ends_with(error), "{shown}");
}

#[test]
fn saved_search_bin_survives_interface_language_changes() {
    use serde_json::json;
    let _turn = English::hold();
    let ctx = egui::Context::default();
    let mut s = english_session();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let mut app = App::new(s, &ctx);
    let s = &mut app.session;
    let expected = s.execute("edit.find", json!({"column":"Media Type","operator":"matches","text":"Sequence"})).unwrap();
    for (source, text) in [("mn", "Эвлүүлэг"), ("fr", "Séquence")] {
        set_lang(&ctx, code_lang(source).unwrap());
        let bin = s.execute("file.newSearchBin", json!({"column":"Media Type","operator":"matches","text":text})).unwrap();
        assert_eq!(bin["items"], expected["items"]);
        for reader in ["en", "fr", "mn", "de"] {
            set_lang(&ctx, code_lang(reader).unwrap());
            let result = s.execute("project.searchBinItems", json!({"bin":bin["bin"]})).unwrap();
            assert_eq!(result["items"], expected["items"], "{source} → {reader}");
            assert_eq!(result["query"], bin["query"]);
        }
    }
}
