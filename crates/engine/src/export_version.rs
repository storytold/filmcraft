//! The version ending of an export file name (`G08_r2.mov`): how it is read, counted and written.
//! Pure text work; the commands in [`crate::export_tools`] look at the folder.
//!
//! The ending is a separator (`_`, `-`, `.` or a space), `r` or `v`, and a number. A bare number is
//! no version.
//!
//! Replace From Folder calls [`split`] for its own reading, so the two cannot drift apart;
//! `export_tests::replace_from_folder_offers_the_newest_versioned_export` runs both together.

/// The version ending of a file stem, as it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ending {
    pub separator: char,
    /// `r` or `v`, in the case it was written in.
    pub letter: char,
    pub number: u32,
}

/// A file name as its stem and its extension (`None` when it has none).
pub(crate) fn stem_and_extension(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    }
}

/// A file stem as its name and its version ending, when it has one.
pub(crate) fn split(stem: &str) -> (&str, Option<Ending>) {
    let head = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let mut before = head.chars().rev();
    let (Some(letter), Some(separator)) = (before.next(), before.next()) else { return (stem, None) };
    if !matches!(letter, 'r' | 'R' | 'v' | 'V') || !matches!(separator, '_' | '-' | '.' | ' ') {
        return (stem, None);
    }
    // the letter and the separator are one byte each
    let base = &head[..head.len() - 2];
    match stem[head.len()..].parse() {
        Ok(number) if !base.is_empty() => (base, Some(Ending { separator, letter, number })),
        _ => (stem, None),
    }
}

/// The next version number for a file `stem`.`extension` in a folder that holds `names`: one more
/// than the highest version of the same name and extension (ASCII letter case ignored). The plain
/// name is version 1. For a plain `stem` the endings of both letters count, as a version is
/// ranked by its number alone; a `stem` with its own ending is that version, and only files of
/// its own letter count.
pub(crate) fn next_number<'a>(names: impl IntoIterator<Item = &'a str>, stem: &str, extension: &str) -> u32 {
    let (base, own) = split(stem);
    let family = own.map(|ending| ending.letter.to_ascii_lowercase());
    let mut highest = own.map_or(0, |ending| ending.number);
    for name in names {
        let (candidate, candidate_extension) = stem_and_extension(name);
        if !candidate_extension.unwrap_or("").eq_ignore_ascii_case(extension) {
            continue;
        }
        let (candidate_base, ending) = split(candidate);
        if !candidate_base.eq_ignore_ascii_case(base) {
            continue;
        }
        let number = match ending {
            None => 1,
            Some(ending) if family.is_none_or(|letter| letter == ending.letter.to_ascii_lowercase()) => ending.number,
            Some(_) => continue,
        };
        highest = highest.max(number);
    }
    highest.saturating_add(1)
}

/// `path` with the version ending `number` before its extension. A name that has a version ending
/// keeps its separator and letter and gets the number; a plain name gets `_r` and the number.
pub(crate) fn with_number(path: &str, number: u32) -> String {
    with_stem(path, |stem| match split(stem) {
        (base, Some(ending)) => format!("{base}{}{}{number}", ending.separator, ending.letter),
        (base, None) => format!("{base}_r{number}"),
    })
}

/// `path` with `_item` at the end of its name, before the version ending when it has one: that one stays the ending.
pub(crate) fn with_item(path: &str, item: usize) -> String {
    with_stem(path, |stem| {
        let (base, _) = split(stem);
        format!("{base}_{item}{}", &stem[base.len()..])
    })
}

/// `path` with the stem of its file name changed by `change`.
fn with_stem(path: &str, change: impl FnOnce(&str) -> String) -> String {
    // the host's separators: on Unix a backslash is a character of the name
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let (folder, name) = path.split_at(path.rfind(separators).map_or(0, |at| at + 1));
    let (stem, extension) = stem_and_extension(name);
    let stem = change(stem);
    match extension {
        Some(extension) => format!("{folder}{stem}.{extension}"),
        None => format!("{folder}{stem}"),
    }
}
