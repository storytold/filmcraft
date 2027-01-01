//! A separate process keeps the native font database cold for the first lookup.
#![cfg(not(target_arch = "wasm32"))]

use filmcraft_text::fonts::{self, FaceData, FaceInfo, FontSource};

struct Installed(Vec<FaceInfo>);

impl FontSource for Installed {
    fn faces(&self) -> Vec<FaceInfo> {
        self.0.clone()
    }
}

// A synthetic sfnt with just a Unicode format 12 cmap. No font file or outlines are copied.
// This exercises lookup, not shaping. Give every character in one range a nonzero glyph.
fn coverage(first: char, last: char) -> Vec<u8> {
    let words = [
        0x00010000,
        0x00010010,
        0, // sfnt header, one table
        u32::from_be_bytes(*b"cmap"),
        0,
        28,
        40, // directory
        1,
        0x0003000a,
        12, // one Windows Unicode full-repertoire subtable
        0x000c0000,
        28,
        0,
        1,
        first as u32,
        last as u32,
        1,
    ];
    words.into_iter().flat_map(u32::to_be_bytes).collect()
}

#[test]
fn bengali_title_finds_a_cold_system_face_without_opening_unrelated_fonts() {
    let dir = tempfile::tempdir().unwrap();
    let installed = |family: &str, bytes: Vec<u8>| {
        let path = dir.path().join(format!("{family}.ttf"));
        std::fs::write(&path, bytes).unwrap();
        FaceInfo { family: family.into(), style: "Regular".into(), weight: 400, italic: false, index: 0, data: FaceData::File(path), origin: "system" }
    };
    let other = installed("Unrelated Fixture", coverage('ক', 'ক'));
    let unused = other.data.clone();
    let missing = installed("Bangla Sangam MN", coverage('A', 'Z'));
    let bengali = installed("Nirmala UI", coverage('ঀ', '\u{9fe}'));
    let bold = FaceInfo { style: "Bold".into(), weight: 700, ..bengali.clone() };
    // The danda sits in the Devanagari block; only this face has it among the system fixtures.
    let danda = installed("Vrinda", coverage('।', '।'));
    let preferred = fonts::resolve("Inter", "Regular").face;
    assert!(!fonts::system_scanned());
    let rejected = missing.data.clone();
    fonts::add_source(&Installed(vec![other, missing, bengali, bold, danda]));
    assert_eq!(fonts::fallback_for('A', preferred), preferred);
    assert_eq!(fonts::fallback_for('\u{10ffff}', preferred), preferred);
    assert!(!fonts::system_scanned());
    // With `CRAFT_FONTS_DIR`, a craft-fonts face covers Bengali and no system face is needed.
    let covered = fonts::all_faces().iter().filter(|f| f.info.origin != "system").any(|f| f.has_char('ক'));
    let selected = fonts::face(fonts::fallback_for('ক', preferred));
    assert!(selected.has_char('ক'), "a cold face must be considered before reporting a missing glyph");
    assert_ne!(selected.info.family, "Unrelated Fixture");
    assert!(covered || selected.info.origin == "system", "no other face covers this, so a system face must be found");
    if selected.info.origin == "system" {
        assert!(fonts::system_scanned(), "an exact Inter match must not prevent discovery on a Bengali miss");
        let heavy = fonts::resolve("Inter", "Bold").face;
        assert_eq!(selected.info.weight, 400);
        assert_eq!(fonts::face(fonts::fallback_for('ক', heavy)).info.weight, 700, "cached Regular must not mask Bold");
        assert_eq!(fonts::fallback_for('ক', preferred), selected.id);
    }
    for c in "খিচুড়ি।".chars() {
        assert!(fonts::face(fonts::fallback_for(c, preferred)).has_char(c), "{c}");
    }
    // A character no listed face has is found once a face that has it is registered. U+09FF is
    // unassigned, so no installed font supplies it.
    assert_eq!(fonts::fallback_for('\u{9ff}', preferred), preferred);
    let late = FaceInfo { family: "Vrinda".into(), style: "Fixture".into(), ..installed("Late", coverage('\u{9ff}', '\u{9ff}')) };
    fonts::add_source(&Installed(vec![late]));
    assert!(fonts::face(fonts::fallback_for('\u{9ff}', preferred)).has_char('\u{9ff}'));
    let FaceData::File(path) = rejected else { unreachable!() };
    std::fs::remove_file(path).unwrap();
    let missing = fonts::all_faces().into_iter().find(|f| f.info.family == "Bangla Sangam MN" && f.info.origin == "system").unwrap();
    assert!(missing.data().is_none(), "a probed face without the character must not stay in memory");
    let FaceData::File(path) = unused else { unreachable!() };
    std::fs::remove_file(path).unwrap();
    let unrelated = fonts::all_faces().into_iter().find(|f| f.info.family == "Unrelated Fixture").unwrap();
    assert!(unrelated.data().is_none(), "do not load all installed fonts looking for one script");
}
