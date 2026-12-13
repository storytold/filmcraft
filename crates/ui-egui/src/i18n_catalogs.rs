//! Build-time composition for optional craft-i18n catalogs and FilmCraft's local fallback.
//!
//! Keep this small framing reader aligned with the pinned catalog format: it checks three TSV
//! fields and the format's three escapes, but leaves key deduplication and catalog semantics to
//! craft-i18n at runtime. That lets its parser skip an invalid provider row and still reach a valid
//! local fallback row with the same decoded context and source. Output retains original rows.

/// Provider rows precede unchanged local rows; runtime lookup selects the first valid matching row.
pub(super) fn merge_app_catalogs(provider: &str, local: &str) -> Result<String, String> {
    let provider_rows = rows(provider)?;
    let local_rows = rows(local)?;
    let mut output = String::new();
    for row in provider_rows.into_iter().chain(local_rows) {
        output.push_str(row);
        output.push('\n');
    }
    Ok(output)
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
    use super::merge_app_catalogs;

    #[test]
    fn provider_rows_precede_local_fallback_without_rewriting_payloads() {
        let provider = "# provider header\n\tOpen\tProvider open\nmenu\tSave {name}\tProvider save {name}\n@plural\t{n} file|{n} files\t{n} fichier|{n} fichiers\n\tOpen\\nrecent\tProvider\\tlabel\n";
        let local = "# local header\n\tOpen\tLocal open\n\tClose\tLocal close\nmenu\tSave {name}\tLocal save {name}\n\tOpen\\nrecent\tLocal label\n";

        let merged = merge_app_catalogs(provider, local).expect("both catalogs have valid TSV framing");

        assert!(merged.contains("\tOpen\tProvider open\n"));
        assert!(merged.contains("\tClose\tLocal close\n"));
        assert!(merged.contains("menu\tSave {name}\tProvider save {name}\n"));
        assert!(merged.contains("menu\tSave {name}\tLocal save {name}\n"));
        assert!(merged.contains("@plural\t{n} file|{n} files\t{n} fichier|{n} fichiers\n"));
        assert!(merged.contains("\tOpen\\nrecent\tProvider\\tlabel\n"));
        assert!(merged.find("\tOpen\tProvider open").unwrap_or(usize::MAX) < merged.find("\tOpen\tLocal open").unwrap_or(0));
    }

    #[test]
    fn runtime_keeps_common_and_english_fallbacks_and_skips_invalid_rows() {
        assert!(merge_app_catalogs("\tBad\trow\\q\n", "\tClose\tLocal close\n").is_err());
        assert!(merge_app_catalogs("\u{feff}\tOpen\tProvider open\n", "").is_ok(), "a leading BOM is accepted");
        assert!(merge_app_catalogs("\tOpen\tProvider\u{feff} open\n", "").is_err(), "an interior BOM is rejected");

        let app = merge_app_catalogs(
            "\tOpen\tProvider open\n\tOpen\\nrecent\tProvider\\tlabel\n\tSave {name}\tEnregistrer\n",
            "\tOpen\tLocal open\n\tOpen\\nrecent\tLocal label\n\tSave {name}\tEnregistrer {name}\n\tClose\tLocal close\n",
        )
        .expect("synthetic rows have valid TSV framing");
        let (i18n, problems) = craft::i18n::I18n::from_owned([("fr".into(), "\tOpen\tCommon open\n\tCommon only\tCommun seulement\n".into(), app)], &["fr"]);
        assert!(problems.is_empty(), "{problems:#?}");
        let lang = i18n.from_code("fr").expect("French is embedded");
        assert_eq!(i18n.t(lang, "Open"), "Provider open");
        assert_eq!(i18n.t(lang, "Open\nrecent"), "Provider\tlabel");
        assert_eq!(i18n.t(lang, "Save {name}"), "Enregistrer {name}");
        assert_eq!(i18n.t(lang, "Close"), "Local close");
        assert_eq!(i18n.t(lang, "Common only"), "Commun seulement");
        assert_eq!(i18n.t(lang, "Missing row"), "Missing row");
    }
}
