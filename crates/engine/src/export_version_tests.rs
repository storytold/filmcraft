//! The version ending of an export file name: the rule itself, without files.

use crate::export_version::{next_number, split, stem_and_extension, with_number};

/// What [`split`] reads from a stem: the name, and the ending's letter (lower case) and number.
fn read(stem: &str) -> (String, Option<(char, u32)>) {
    let (base, ending) = split(stem);
    (base.to_string(), ending.map(|e| (e.letter.to_ascii_lowercase(), e.number)))
}

/// The rule of a version ending: a separator (`_`, `-`, `.` or a space), `r` or `v`, and a number;
/// a bare number is no version. An export with Version Number on must write an ending that is read
/// back as that number of that name.
#[test]
fn version_endings_are_read_back_as_written() {
    // what the export writes is read back as the same name and number
    for name in ["G08", "My Clip", "a.b"] {
        for number in [1u32, 2, 12] {
            let written = with_number(&format!("{name}.mov"), number);
            let (stem, extension) = stem_and_extension(&written);
            assert_eq!(extension, Some("mov"), "{written}");
            assert_eq!(read(stem), (name.to_string(), Some(('r', number))), "{written}");
        }
    }
    // every separator and both letters, in either case, are read; the ending is kept as written
    for separator in ['_', '-', '.', ' '] {
        for letter in ['r', 'R', 'v', 'V'] {
            let stem = format!("G08{separator}{letter}7");
            assert_eq!(read(&stem), ("G08".to_string(), Some((letter.to_ascii_lowercase(), 7))), "{stem}");
            let ending = split(&stem).1.unwrap();
            assert_eq!((ending.separator, ending.letter), (separator, letter), "{stem}");
        }
    }
    // no version: a bare number, no separator, another letter, no number, no name, a number that
    // is too large to be one, text after the number
    for stem in ["G08", "IMG_0012", "G08_2", "G08r2", "G08_x2", "G08_r", "_r2", "G08_r99999999999", "G08_r2_final", ""] {
        assert_eq!(read(stem), (stem.to_string(), None), "{stem:?}");
    }
    // padding is read as the number
    assert_eq!(read("G08_r002"), ("G08".to_string(), Some(('r', 2))));
}

/// Rules 3 to 5 of the design: one more than the highest version of the same name and extension;
/// the plain name is version 1; for a plain name both letters count, for a name with its own ending
/// only its own letter (as Replace From Folder ranks them).
#[test]
fn next_number_is_one_more_than_the_highest() {
    let rows: &[(&[&str], &str, u32)] = &[
        // nothing there, the plain name, a higher version, a gap
        (&[], "G08", 1),
        (&["G08.mov"], "G08", 2),
        (&["G08.mov", "G08_r2.mov"], "G08", 3),
        (&["G08_r2.mov", "G08_r5.mov"], "G08", 6),
        // every separator counts
        (&["G08-r5.mov"], "G08", 6),
        (&["G08.r5.mov"], "G08", 6),
        (&["G08 r5.mov"], "G08", 6),
        // a plain name counts both letters: Replace From Folder ranks them by the number alone
        (&["G08.mov", "G08_v9.mov"], "G08", 10),
        (&["G08_v3.mov", "G08_r2.mov"], "G08", 4),
        // letter case of the files is ignored
        (&["G08_R4.MOV"], "G08", 5),
        (&["g08_r4.mov"], "G08", 5),
        (&["G08.MOV"], "g08", 2),
        // not counted: another extension, none, a bare number, text after the number, another name
        (&["G08_r9.mp4", "G08_r8", "G08_2.mov", "G08_r2_final.mov", "G09_r7.mov", "G080_r7.mov"], "G08", 1),
        // a name with its own ending counts as that version, and only its own letter counts
        (&[], "G08_r2", 3),
        (&["G08_r7.mov"], "G08_v2", 3),
        (&["G08_r5.mov", "G08_v9.mov"], "G08_r2", 6),
        (&["G08.mov"], "G08_r2", 3),
        (&["G08_r6.mov"], "G08_R2", 7),
        (&[], "G08_r002", 3),
        // a date used as a version passes 9999
        (&["G08_r20261214.mov"], "G08", 20_261_215),
    ];
    for (names, stem, expected) in rows {
        assert_eq!(next_number(names.iter().copied(), stem, "mov"), *expected, "{stem} next to {names:?}");
    }
    // the highest number there is does not wrap around
    assert_eq!(next_number(["G08_r4294967295.mov"], "G08", "mov"), u32::MAX);
    // the ending a name has is kept when its number is replaced, a plain name gets `_r`
    assert_eq!(with_number("/out/G08.mov", 2), "/out/G08_r2.mov");
    assert_eq!(with_number("/out/G08_r002.mov", 3), "/out/G08_r3.mov");
    assert_eq!(with_number("/out/G08-V2.mov", 3), "/out/G08-V3.mov");
    assert_eq!(with_number("/out.dir/G08", 4), "/out.dir/G08_r4");
    // the name is cut from its folder as the host does: on Unix a backslash is part of the name
    if cfg!(windows) {
        assert_eq!(with_number("C:\\out\\G08_r2.mov", 3), "C:\\out\\G08_r3.mov");
    } else {
        assert_eq!(with_number("/out/a\\G08_r2.wav", 3), "/out/a\\G08_r3.wav");
        assert_eq!(with_number("/out/a\\.wav", 1), "/out/a\\_r1.wav");
    }
}

/// A backslash is part of a file name where it does not separate folders: the number goes before the extension.
#[cfg(not(windows))]
#[test]
fn a_backslash_in_a_file_name_stays_in_the_name() {
    assert_eq!(with_number("/out/clip\\.wav", 1), "/out/clip\\_r1.wav");
}
