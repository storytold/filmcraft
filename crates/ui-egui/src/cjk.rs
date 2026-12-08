//! Chinese fallback fonts for document text in the interface, independent of UI language.
//! Optional craft-fonts are preferred; native builds without them reuse one installed face.

use std::sync::OnceLock;

const SAMPLE: &str = "中文轨道配乐音效简体汉语繁體漢語车";

pub(crate) fn craft_fonts() -> impl Iterator<Item = &'static filmcraft_text::fonts::CraftFont> {
    filmcraft_text::fonts::CRAFT_FONTS.iter().filter(|f| f.scripts.iter().any(|s| matches!(*s, "Hans" | "Hant")))
}

// Hangul: neither the UI fonts nor the Chinese/Japanese fallbacks have it, so typed, pasted and
// IME-composed Korean drew as missing-glyph boxes (artcraft#2093).
const KOREAN_SAMPLE: &str = "한국어입력테스트";

/// Whether `crate::ui_fonts` has a Hangul face to add (a craft-fonts face, or an installed system
/// face that `SystemCandidates` can load). Returns `None` while font discovery is still pending.
pub(crate) fn korean_available_in(ctx: Option<&egui::Context>) -> Option<bool> {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    let craft = filmcraft_text::fonts::CRAFT_FONTS.iter().any(|f| f.scripts.iter().any(|s| matches!(*s, "Kore" | "Hang")));
    available_for(craft, "Hang", None, KOREAN_SAMPLE, &AVAILABLE, ctx)
}

/// Whether `crate::ui_fonts` has a Chinese face to add: craft-fonts Hans/Hant faces, or an
/// installed system face that `SystemCandidates` can load. Returns `None` while discovery is pending.
pub(crate) fn available_in(ctx: Option<&egui::Context>) -> Option<bool> {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    available_for(craft_fonts().next().is_some(), "Hani", Some("zh-CN"), SAMPLE, &AVAILABLE, ctx)
}

fn available_for(craft_any: bool, script: &str, locale: Option<&str>, sample: &str, cache: &OnceLock<bool>, ctx: Option<&egui::Context>) -> Option<bool> {
    if craft_any {
        return Some(true);
    }
    if let Some(&cached) = cache.get() {
        return Some(cached);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (script, locale, sample, ctx);
        let _ = cache.set(false);
        Some(false)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use craft_ui::fonts::{FontCandidates as _, I18nScripts, LanguageScripts as _, SystemCandidates};

        let candidates = SystemCandidates;
        let pending = candidates.pending();
        let han = locale.and_then(|l| I18nScripts.han(l));
        let found = candidates.files(script, han).into_iter().any(|path| filmcraft_text::fonts::file_covers_text(&path, sample));
        if found {
            let _ = cache.set(true);
            return Some(true);
        }
        if pending {
            if let Some(ctx) = ctx {
                let wake_ctx = ctx.clone();
                candidates.wake_when_ready(craft_host::Wake::new(move || wake_ctx.request_repaint()));
            }
            return None;
        }
        let _ = cache.set(false);
        Some(false)
    }
}

#[cfg(test)]
mod font_blob_tests {
    use std::sync::Arc;

    use egui::{Color32, FontData, FontId};

    /// `FontData::from_blob` retains the TTC face index when constructed from a shared blob.
    #[test]
    fn a_ttc_face_index_survives_font_data_construction() {
        let font = FontData::from_blob(Arc::new(vec![0u8; 4]), 7);
        assert_eq!(font.index, 7, "the face index must travel with the shared blob");
    }

    /// Thai file and clip names need a Thai face in every UI font family (#3374): craft-fonts' Noto
    /// Sans Thai when built with it, else an installed one via `SystemCandidates`. Skipped on a
    /// machine with neither.
    #[test]
    fn install_adds_a_thai_face_to_every_family() {
        const THAI: &str = "ภาพถ่ายภาษาไทย";
        let has_craft_thai = filmcraft_text::fonts::CRAFT_FONTS.iter().any(|f| f.scripts.contains(&"Thai"));
        #[cfg(not(target_arch = "wasm32"))]
        let has_system_thai = {
            use craft_ui::fonts::{FontCandidates as _, SystemCandidates};
            SystemCandidates.files("Thai", None).into_iter().any(|path| filmcraft_text::fonts::file_covers_text(&path, THAI))
        };
        #[cfg(target_arch = "wasm32")]
        let has_system_thai = false;
        if !has_craft_thai && !has_system_thai {
            eprintln!("skipped: no craft-fonts Thai face and no installed Thai font");
            return;
        }
        let ctx = egui::Context::default();
        crate::ui_fonts().install(&ctx);
        for _ in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for family in crate::theme::font_families() {
                    ui.label(egui::RichText::new(THAI).font(FontId::new(13.0, family)));
                }
            });
            out.textures_delta.clear();
        }
        ctx.fonts_mut(|f| {
            for family in crate::theme::font_families() {
                let font = FontId::new(13.0, family);
                let missing = f.layout_no_wrap("\u{fffd}".into(), font.clone(), Color32::WHITE);
                let missing_uv = missing.rows[0].glyphs[0].uv_rect;
                let galley = f.layout_no_wrap(THAI.into(), font.clone(), Color32::WHITE);
                let glyphs: Vec<_> = galley.rows.iter().flat_map(|r| &r.glyphs).collect();
                assert!(!glyphs.is_empty(), "expected laid out glyphs in {font:?}");
                assert!(glyphs.iter().any(|g| !g.uv_rect.is_nothing() && g.uv_rect != missing_uv), "no rendered Thai glyphs in {font:?}");
                for glyph in glyphs {
                    assert_ne!(glyph.uv_rect, missing_uv, "missing {} in {font:?}", glyph.chr);
                }
            }
        });
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
    }
}
