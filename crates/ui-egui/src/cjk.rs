//! Chinese fallback fonts for document text in the interface, independent of UI language.
//! Optional craft-fonts are preferred; native builds without them reuse one installed face.

use std::sync::{Arc, OnceLock};

use egui::FontData;

const SAMPLE: &str = "中文轨道配乐音效简体汉语繁體漢語车";

pub(crate) fn craft_fonts() -> impl Iterator<Item = &'static filmcraft_text::fonts::CraftFont> {
    filmcraft_text::fonts::CRAFT_FONTS.iter().filter(|f| f.scripts.iter().any(|s| matches!(*s, "Hans" | "Hant")))
}

// Hangul: neither the UI fonts nor the Chinese/Japanese fallbacks have it, so typed, pasted and
// IME-composed Korean drew as missing-glyph boxes (artcraft#2093).
const KOREAN_SAMPLE: &str = "한국어입력테스트";
const KOREAN_PREFERRED: &[&str] = &["Malgun Gothic", "Apple SD Gothic Neo", "Noto Sans CJK KR", "Noto Sans KR", "Source Han Sans K", "NanumGothic"];

#[cfg(test)]
pub(crate) const KOREAN_FACE: &str = "system-korean";

fn korean_font() -> Option<Arc<FontData>> {
    static FONT: OnceLock<Option<Arc<FontData>>> = OnceLock::new();
    FONT.get_or_init(|| find_system_font(KOREAN_SAMPLE, KOREAN_PREFERRED)).clone()
}

/// Whether `crate::ui_fonts` has a Hangul face to add (an installed system face; none is bundled).
/// The Korean interface needs one.
pub(crate) fn korean_available() -> bool {
    korean_font().is_some()
}

/// Whether `crate::ui_fonts` has a Chinese face to add: craft-fonts Hans/Hant faces, or an
/// installed system face that `SystemCandidates` can load. The Simplified Chinese interface needs one.
pub(crate) fn available() -> bool {
    craft_fonts().next().is_some() || system_han_available()
}

fn system_han_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::mpsc;
            use std::time::Duration;

            use craft_ui::fonts::{FontCandidates as _, I18nScripts, LanguageScripts as _, SystemCandidates};
            let candidates = SystemCandidates;
            if candidates.pending() {
                let (tx, rx) = mpsc::channel();
                candidates.wake_when_ready(craft_host::Wake::new(move || {
                    let _ = tx.send(());
                }));
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
            candidates
                .files("Hani", I18nScripts.han("zh-CN"))
                .into_iter()
                .any(|path| std::fs::read(&path).ok().is_some_and(|bytes| SAMPLE.chars().all(|c| candidates.covers(&bytes, c).is_some())))
        }
    })
}

/// A font collection's face index matters: Windows CJK UI fonts commonly live in TTC files.
/// Keep the owned bytes behind an Arc so theme reinstalls do not reread or leak a font file.
fn find_system_font(sample: &str, preferred: &[&str]) -> Option<Arc<FontData>> {
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    filmcraft_text::fonts::scan_system();
    let faces: Vec<_> = filmcraft_text::fonts::all_faces().into_iter().filter(|f| f.info.origin == "system" && !f.info.italic).collect();
    let covers = |f: &filmcraft_text::fonts::Face| f.covers_text(sample);
    let by_weight = |f: &&Arc<filmcraft_text::fonts::Face>| f.info.weight.abs_diff(400);
    let found = preferred.iter().find_map(|name| faces.iter().filter(|f| f.info.family.eq_ignore_ascii_case(name) && covers(f)).min_by_key(by_weight));
    let face = found.or_else(|| faces.iter().filter(|f| covers(f)).min_by_key(by_weight))?;
    Some(Arc::new(FontData::from_blob(Arc::new(face.data()?), face.info.index)))
}

#[cfg(test)]
mod font_blob_tests {
    use super::*;

    /// `FontData::from_blob` retains the TTC face index when constructed from a shared blob.
    #[test]
    fn a_ttc_face_index_survives_font_data_construction() {
        let font = FontData::from_blob(Arc::new(vec![0u8; 4]), 7);
        assert_eq!(font.index, 7, "the face index must travel with the shared blob");
    }
}
