//! Build-time composition for optional craft-i18n catalogs and FilmCraft's local fallback.
//!
//! Check TSV framing and use the pinned craft-i18n parser to deduplicate valid decoded keys.
//! Invalid provider rows remain in the output for runtime diagnostics and local fallback.
//! Output retains the original text of each selected row.

use std::{collections::HashMap, fmt::Write as _, fs, path::Path};

pub(super) const APP_LOCALES: &[(&str, &str)] = &[
    ("bs", "bs"),
    ("cs", "cs"),
    ("de", "de"),
    ("es", "es"),
    ("fr", "fr"),
    ("hi", "hi"),
    ("id", "id"),
    ("it", "it"),
    ("ja", "ja"),
    ("ko", "ko"),
    ("pl", "pl"),
    ("pt-br", "pt-br"),
    ("ru", "ru"),
    ("sv", "sv"),
    ("tr", "tr"),
    ("uk", "uk"),
    ("zh-cn", "zh-hans"),
];

/// Generate embedded catalogs from an optional provider and the unchanged app-local fallback.
pub(super) fn generate_catalogs(local: &Path, provider: Option<&Path>, mut rerun_if_changed: impl FnMut(&Path)) -> Result<String, String> {
    if let Some(provider) = provider {
        validate_provider_root(provider, &mut rerun_if_changed)?;
    }

    let mut locales = APP_LOCALES.to_vec();
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") {
        locales.push(("zh-tw", "zh-tw"));
    }
    let mut output = String::from("pub static EMBEDDED: &Embedded = &[\n");
    for &(locale, provider_locale) in &locales {
        let local_path = local.join(format!("{locale}.tsv"));
        rerun_if_changed(&local_path);
        if let Some(provider) = provider {
            let local_catalog = fs::read_to_string(&local_path).map_err(|error| format!("{}: {error}", local_path.display()))?;
            let locale_dir = provider.join("locales").join(provider_locale);
            let common_path = locale_dir.join("common.tsv");
            let common = read_optional_catalog(&common_path, &mut rerun_if_changed)?;
            validate_catalog(&common, locale).map_err(|error| format!("{}: {error}", common_path.display()))?;
            let provider_app_path = locale_dir.join("filmcraft.tsv");
            let provider_app = read_optional_catalog(&provider_app_path, &mut rerun_if_changed)?;
            let app = merge_app_catalogs(&provider_app, &local_catalog, locale)
                .map_err(|error| format!("{} with {}: {error}", provider_app_path.display(), local_path.display()))?;
            let _ = writeln!(output, "    ({locale:?}, {common:?}, {app:?}),");
        } else {
            let _ = writeln!(output, "    ({locale:?}, \"\", include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/i18n/{locale}.tsv\"))),");
        }
    }
    output.push_str("];\n");
    Ok(output)
}

/// Required builds reject a missing provider before generating catalogs.
pub(super) fn generate_required_catalogs(local: &Path, provider: &Path, rerun_if_changed: impl FnMut(&Path)) -> Result<String, String> {
    generate_catalogs(local, Some(provider), rerun_if_changed)
}

fn validate_provider_root(provider: &Path, rerun_if_changed: &mut impl FnMut(&Path)) -> Result<(), String> {
    let locales = provider.join("locales");
    if !provider.is_absolute() || !locales.is_dir() {
        return Err(format!("{} is not an absolute craft-i18n checkout with a locales directory", provider.display()));
    }
    rerun_if_changed(&locales);

    for entry in fs::read_dir(&locales).map_err(|error| format!("{}: {error}", locales.display()))? {
        let entry = entry.map_err(|error| format!("{}: {error}", locales.display()))?;
        let locale = entry.path();
        if !entry.file_type().map_err(|error| format!("{}: {error}", locale.display()))?.is_dir() {
            continue;
        }
        rerun_if_changed(&locale);
        for name in ["common.tsv", "filmcraft.tsv"] {
            let catalog = locale.join(name);
            rerun_if_changed(&catalog);
            match fs::metadata(&catalog) {
                Ok(metadata) if metadata.is_file() => return Ok(()),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", catalog.display())),
            }
        }
    }
    Err(format!("{} contains no common.tsv or filmcraft.tsv catalog under locales", provider.display()))
}

fn read_optional_catalog(path: &Path, rerun_if_changed: &mut impl FnMut(&Path)) -> Result<String, String> {
    rerun_if_changed(path);
    match fs::read_to_string(path) {
        Ok(catalog) => Ok(catalog),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Provider rows precede unchanged local rows; runtime lookup selects the first valid matching row.
pub(super) fn merge_app_catalogs(provider: &str, local: &str, locale: &str) -> Result<String, String> {
    validate_catalog(local, locale)?;
    let provider_rows = rows(provider)?;
    let local_rows = rows(local)?;
    let mut provider_keys = HashMap::new();
    let mut output = String::new();
    for row in provider_rows {
        if let Ok(entry) = craft_i18n::catalog::parse_row(row, craft_i18n::plural_forms(locale)) {
            let key = (entry.context, entry.source);
            match provider_keys.entry(key) {
                std::collections::hash_map::Entry::Occupied(previous) => {
                    if previous.get() != &entry.translation {
                        return Err(format!("provider catalog has conflicting translations for {:?} / {:?}", previous.key().0, previous.key().1));
                    }
                    continue;
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(entry.translation);
                }
            }
        }
        output.push_str(row);
        output.push('\n');
    }
    for row in local_rows {
        if let Ok(entry) = craft_i18n::catalog::parse_row(row, craft_i18n::plural_forms(locale))
            && provider_keys.contains_key(&(entry.context, entry.source))
        {
            continue;
        }
        output.push_str(row);
        output.push('\n');
    }
    Ok(output)
}

fn validate_catalog(text: &str, locale: &str) -> Result<(), String> {
    let (_, problems) = craft_i18n::catalog::parse(text, craft_i18n::plural_forms(locale));
    if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
}

fn rows(text: &str) -> Result<Vec<&str>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut columns = line.split('\t');
        let (Some(context), Some(source), Some(translation), None) = (columns.next(), columns.next(), columns.next(), columns.next()) else {
            return Err(format!("line {}: expected exactly three TSV columns", index + 1));
        };
        if source.is_empty() || translation.is_empty() {
            return Err(format!("line {}: source and translation must be non-empty", index + 1));
        }
        if line.chars().any(|character| character != '\t' && (character.is_control() || character == '\u{feff}')) {
            return Err(format!("line {}: control character outside a TSV separator", index + 1));
        }
        unescape(context).map_err(|error| format!("line {} context: {error}", index + 1))?;
        unescape(source).map_err(|error| format!("line {} source: {error}", index + 1))?;
        unescape(translation).map_err(|error| format!("line {} translation: {error}", index + 1))?;
        rows.push(line);
    }
    Ok(rows)
}

fn unescape(text: &str) -> Result<String, String> {
    let mut output = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('\\') => output.push('\\'),
            Some(other) => return Err(format!("unknown escape \\{other}")),
            None => return Err("trailing backslash".into()),
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::{APP_LOCALES, generate_catalogs, generate_required_catalogs, merge_app_catalogs};

    fn local_fixture(root: &Path) {
        for &(locale, _) in APP_LOCALES {
            fs::write(root.join(format!("{locale}.tsv")), format!("\tLocal {locale}\tLocal fallback\n")).unwrap();
        }
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") {
            fs::write(root.join("zh-tw.tsv"), "\tLocal zh-tw\tLocal fallback\n").unwrap();
        }
    }

    #[test]
    fn provider_rows_precede_local_fallback_without_rewriting_payloads() {
        let provider = "# provider header\n\tOpen\tProvider open\nmenu\tSave {name}\tProvider save {name}\n@plural\t{n} file|{n} files\t{n} fichier|{n} fichiers\n\tOpen\\nrecent\tProvider\\tlabel\n";
        let local = "# local header\n\tOpen\tLocal open\n\tClose\tLocal close\nmenu\tSave {name}\tLocal save {name}\n\tOpen\\nrecent\tLocal label\n";

        let merged = merge_app_catalogs(provider, local, "fr").expect("both catalogs have valid TSV framing");

        assert!(merged.contains("\tOpen\tProvider open\n"));
        assert!(merged.contains("\tClose\tLocal close\n"));
        assert!(merged.contains("menu\tSave {name}\tProvider save {name}\n"));
        assert!(!merged.contains("menu\tSave {name}\tLocal save {name}\n"));
        assert!(merged.contains("@plural\t{n} file|{n} files\t{n} fichier|{n} fichiers\n"));
        assert!(merged.contains("\tOpen\\nrecent\tProvider\\tlabel\n"));
        assert!(!merged.contains("\tOpen\\nrecent\tLocal label\n"));
        assert!(merged.find("\tOpen\tProvider open").unwrap_or(usize::MAX) < merged.find("\tClose\tLocal close").unwrap_or(0));
    }

    #[test]
    fn identical_provider_rows_are_stable_but_conflicting_provider_rows_fail() {
        let repeated = merge_app_catalogs("\tOpen\tProvider open\n\tOpen\tProvider open\n", "\tOpen\tLocal open\n", "fr")
            .expect("identical provider repeats keep first valid row");
        assert_eq!(repeated.matches("\tOpen\tProvider open\n").count(), 1);
        assert!(!repeated.contains("Local open"), "valid provider translation takes precedence over local fallback");

        let error = merge_app_catalogs("\tOpen\tFirst\n\tOpen\tSecond\n", "\tOpen\tLocal open\n", "fr").unwrap_err();
        assert!(error.contains("conflicting translations"), "{error}");
    }

    #[test]
    fn runtime_keeps_common_and_english_fallbacks_and_skips_invalid_rows() {
        assert!(merge_app_catalogs("\tBad\trow\\q\n", "\tClose\tLocal close\n", "fr").is_err());
        assert!(merge_app_catalogs("\u{feff}\tOpen\tProvider open\n", "", "fr").is_ok(), "a leading BOM is accepted");
        assert!(merge_app_catalogs("\tOpen\tProvider\u{feff} open\n", "", "fr").is_err(), "an interior BOM is rejected");

        let app = merge_app_catalogs(
            "\tOpen\tProvider open\n\tOpen\\nrecent\tProvider\\tlabel\n\tSave {name}\tEnregistrer\n",
            "\tOpen\tLocal open\n\tOpen\\nrecent\tLocal label\n\tSave {name}\tEnregistrer {name}\n\tClose\tLocal close\n",
            "fr",
        )
        .expect("synthetic rows have valid TSV framing");
        let (i18n, problems) = craft::i18n::I18n::from_owned([("fr".into(), "\tOpen\tCommon open\n\tCommon only\tCommun seulement\n".into(), app)], &["fr"]);
        assert!(problems.is_empty(), "all fixture locales are offered: {problems:#?}");
        let catalog_problems = i18n.check_all();
        assert_eq!(catalog_problems.len(), 1, "the runtime parser reports the invalid provider row: {catalog_problems:#?}");
        let lang = i18n.from_code("fr").expect("French is embedded");
        assert_eq!(i18n.t(lang, "Open"), "Provider open");
        assert_eq!(i18n.t(lang, "Open\nrecent"), "Provider\tlabel");
        assert_eq!(i18n.t(lang, "Save {name}"), "Enregistrer {name}");
        assert_eq!(i18n.t(lang, "Close"), "Local close");
        assert_eq!(i18n.t(lang, "Common only"), "Commun seulement");
        assert_eq!(i18n.t(lang, "Missing row"), "Missing row");
    }

    #[test]
    fn required_provider_rejects_empty_locales_tree() {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("app");
        fs::create_dir(&local).unwrap();
        local_fixture(&local);
        let provider = temp.path().join("provider");
        fs::create_dir_all(provider.join("locales")).unwrap();

        let error = generate_required_catalogs(&local, &provider, |_| {}).unwrap_err();

        assert!(error.contains("no common.tsv or filmcraft.tsv catalog under locales"), "{error}");
    }

    #[test]
    fn provider_witness_is_shared_across_locales_and_missing_app_catalog_falls_back() {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("app");
        fs::create_dir(&local).unwrap();
        local_fixture(&local);
        let provider = temp.path().join("provider");
        let german = provider.join("locales/de");
        fs::create_dir_all(&german).unwrap();
        fs::write(german.join("filmcraft.tsv"), "\tLocal de\tProvider translation\n").unwrap();

        let catalogs = generate_required_catalogs(&local, &provider, |_| {}).unwrap();

        assert!(catalogs.contains("(\"de\", \"\", \"\\tLocal de\\tProvider translation\\n\"),"));
        assert!(catalogs.contains("(\"fr\", \"\", \"\\tLocal fr\\tLocal fallback\\n\"),"), "missing French provider files retain local fallback");
    }

    #[test]
    fn absent_optional_provider_keeps_local_include_fallback() {
        let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/i18n");

        let catalogs = generate_catalogs(&local, None, |_| {}).unwrap();

        assert!(catalogs.contains("(\"bs\", \"\", include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/i18n/bs.tsv\"))),"));
        assert!(catalogs.contains("(\"zh-cn\", \"\", include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/i18n/zh-cn.tsv\"))),"));
    }
}
