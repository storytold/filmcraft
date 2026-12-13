//! Bake the contributor credits into the binary as static Rust tables of the `Row` and `ModelRow`
//! structs that `src/panels/about.rs` declares. Nothing is read at run time.
//!
//! - contributors/contributors.json: commit stats per GitHub username, with a mark for whose
//!   people.toml entry is verified.
//! - contributors/people.toml: the names people chose for themselves. A name is used only when the
//!   JSON says the entry was verified (`people_entry`).
//!
//! A missing or malformed file gives empty tables (or no names) and a warning.

use std::fmt::Write as _;

use craft_i18n::catalog::{escape, parse};
use serde_json::Value;

fn main() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contributors");
    let json = read(&dir.join("contributors.json"), "the About window shows no contributors", |t| serde_json::from_str::<Value>(t).map_err(|e| e.to_string()))
        .unwrap_or(Value::Null);
    let people =
        read(&dir.join("people.toml"), "contributors are shown by username only", |t| t.parse::<toml::Table>().map_err(|e| e.to_string())).unwrap_or_default();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default()).join("credits.rs");
    if let Err(e) = std::fs::write(&out, generate(&json, &people)) {
        println!("cargo::warning=writing {}: {e}", out.display());
    }

    println!("cargo::rerun-if-env-changed=CRAFT_I18N_DIR");
    let i18n_out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default()).join("i18n_catalogs.rs");
    match generate_catalogs(std::env::var_os("CRAFT_I18N_DIR").as_deref()) {
        Ok(catalogs) => {
            if let Err(e) = std::fs::write(&i18n_out, catalogs) {
                println!("cargo::warning=writing {}: {e}", i18n_out.display());
            }
        }
        Err(e) => {
            println!("cargo::warning=translation catalogs: {e}; using app-local catalogs");
            match generate_catalogs(None) {
                Ok(catalogs) => {
                    if let Err(error) = std::fs::write(&i18n_out, catalogs) {
                        println!("cargo::warning=writing {}: {error}", i18n_out.display());
                    }
                }
                Err(error) => println!("cargo::warning=app-local translation catalogs: {error}"),
            }
        }
    }
}

const APP_LOCALES: &[(&str, &str)] = &[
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

fn generate_catalogs(provider: Option<&std::ffi::OsStr>) -> Result<String, String> {
    let local = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/i18n");
    let provider = provider.map(|path| std::path::Path::new(path));
    let mut output = String::from("pub static EMBEDDED: [(&str, &str, &str); 17] = [\n");
    for &(locale, provider_locale) in APP_LOCALES {
        let local_path = local.join(format!("{locale}.tsv"));
        println!("cargo::rerun-if-changed={}", local_path.display());
        if let Some(provider) = provider {
            let local_catalog = std::fs::read_to_string(&local_path).map_err(|error| format!("{}: {error}", local_path.display()))?;
            let locale_dir = provider.join("locales").join(provider_locale);
            let common = read_optional_catalog(&locale_dir.join("common.tsv"))?;
            let provider_app = read_optional_catalog(&locale_dir.join("filmcraft.tsv"))?;
            let app = merge_app_catalogs(locale, &provider_app, &local_catalog)?;
            let _ = writeln!(output, "    ({locale:?}, {common:?}, {app:?}),");
        } else {
            let _ = writeln!(output, "    ({locale:?}, \"\", include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/src/i18n/{locale}.tsv\"))),");
        }
    }
    output.push_str("];\n");
    Ok(output)
}

fn read_optional_catalog(path: &std::path::Path) -> Result<String, String> {
    println!("cargo::rerun-if-changed={}", path.display());
    match std::fs::read_to_string(path) {
        Ok(catalog) => Ok(catalog),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Provider app rows win; existing local rows remain an offline and incremental-coverage fallback.
fn merge_app_catalogs(locale: &str, provider: &str, local: &str) -> Result<String, String> {
    use std::collections::HashSet;

    let forms = craft_i18n::plural_forms(locale);
    let (provider_rows, provider_problems) = parse(provider, forms);
    let (local_rows, local_problems) = parse(local, forms);
    if !provider_problems.is_empty() || !local_problems.is_empty() {
        return Err(format!("{locale}: invalid catalog rows: {provider_problems:?}; {local_problems:?}"));
    }
    let mut seen = HashSet::new();
    let mut output = String::new();
    for row in provider_rows.into_iter().chain(local_rows) {
        if seen.insert((row.context.clone(), row.source.clone())) {
            let _ = writeln!(output, "{}\t{}\t{}", escape(&row.context), escape(&row.source), escape(&row.translation));
        }
    }
    Ok(output)
}

fn read<T>(path: &std::path::Path, fallback: &str, parse: impl Fn(&str) -> Result<T, String>) -> Option<T> {
    println!("cargo::rerun-if-changed={}", path.display());
    let r = std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| parse(&t));
    if let Err(e) = &r {
        println!("cargo::warning={}: {e}; {fallback}", path.display());
    }
    r.ok()
}

/// A non-empty string field of someone's people.toml entry, as a Rust `Option<&str>` literal.
fn name(v: Option<&str>) -> String {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        Some(x) => format!("Some({x:?})"),
        None => "None".into(),
    }
}

fn s(v: &Value, k: &str) -> String {
    format!("{:?}", v.get(k).and_then(Value::as_str).unwrap_or(""))
}

fn n(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

fn rows(json: &Value, k: &str) -> Vec<Value> {
    json.get(k).and_then(Value::as_array).cloned().unwrap_or_default()
}

fn generate(json: &Value, people: &toml::Table) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "static TOTAL_COMMITS: u64 = {};", n(json, "commits"));
    let _ = writeln!(o, "static CONTRIBUTORS: &[Row] = &[");
    for c in rows(json, "contributors") {
        let login = c.get("login").and_then(Value::as_str).unwrap_or("");
        if login.is_empty() {
            continue;
        }
        // Names only from a verified, self-chosen people.toml entry.
        let entry = people.get("people").and_then(|p| p.get(login)).filter(|_| c.get("people_entry").and_then(Value::as_bool) == Some(true));
        let field = |k: &str| entry.and_then(|e| e.get(k)).and_then(toml::Value::as_str);
        let synced = entry.and_then(|e| e.get("sync_github_name")).and_then(toml::Value::as_bool) == Some(true);
        let display =
            field("display_name").filter(|s| !s.trim().is_empty()).or_else(|| if synced { c.get("github_name").and_then(Value::as_str) } else { None });
        let _ = writeln!(
            o,
            "    Row {{ login: {login:?}, display_name: {}, real_name: {}, prs: {}, commits: {}, lines_added: {}, lines_deleted: {}, binary_added: {}, binary_deleted: {}, first_commit: {}, last_commit: {} }},",
            name(display),
            name(field("real_name")),
            n(&c, "prs"),
            n(&c, "commits"),
            n(&c, "lines_added"),
            n(&c, "lines_deleted"),
            n(&c, "binary_added"),
            n(&c, "binary_deleted"),
            s(&c, "first_commit"),
            s(&c, "last_commit"),
        );
    }
    let _ = writeln!(o, "];");
    let _ = writeln!(o, "static MODELS: &[ModelRow] = &[");
    for m in rows(json, "models") {
        let _ = writeln!(
            o,
            "    ModelRow {{ company: {}, model: {}, version: {}, commits: {}, lines_added: {}, lines_deleted: {} }},",
            s(&m, "company"),
            s(&m, "model"),
            s(&m, "version"),
            n(&m, "commits"),
            n(&m, "lines_added"),
            n(&m, "lines_deleted"),
        );
    }
    let _ = writeln!(o, "];");
    o
}

#[cfg(test)]
mod i18n_tests {
    use super::merge_app_catalogs;
    use craft_i18n::catalog::parse;

    #[test]
    fn provider_app_rows_win_while_local_rows_fill_gaps() {
        let provider = "\tOpen\tProvider open\n\tSave {name}\tProvider save {name}\n";
        let local = "\tOpen\tLocal open\n\tClose\tLocal close\n\tSave {name}\tLocal save {name}\n";
        let merged = merge_app_catalogs("fr", provider, local).expect("synthetic catalogs are valid");
        let (rows, problems) = parse(&merged, craft_i18n::plural_forms("fr"));

        assert!(problems.is_empty(), "{problems:#?}");
        assert_eq!(rows.iter().find(|row| row.source == "Open").map(|row| row.translation.as_str()), Some("Provider open"));
        assert_eq!(rows.iter().find(|row| row.source == "Close").map(|row| row.translation.as_str()), Some("Local close"));
        assert_eq!(rows.iter().find(|row| row.source == "Save {name}").map(|row| row.translation.as_str()), Some("Provider save {name}"));

        let (i18n, problems) = craft_i18n::I18n::from_owned([("fr".into(), "\tOpen\tCommon open\n\tCommon only\tCommun seulement\n".into(), merged)], &["fr"]);
        assert!(problems.is_empty(), "{problems:#?}");
        let lang = i18n.from_code("fr").expect("French is embedded");
        assert_eq!(i18n.t(lang, "Open"), "Provider open");
        assert_eq!(i18n.t(lang, "Common only"), "Commun seulement");
        assert_eq!(i18n.t(lang, "Missing row"), "Missing row");
    }

    #[test]
    fn malformed_provider_rows_do_not_silently_disable_local_catalogs() {
        let result = merge_app_catalogs("fr", "\tSave {name}\tEnregistrer\n", "\tClose\tFermer\n");
        assert!(result.is_err(), "a provider placeholder mismatch must fail catalog composition");
    }
}
