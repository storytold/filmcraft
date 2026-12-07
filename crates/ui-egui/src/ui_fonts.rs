//! The app's interface font stack: FilmCraft's bundled UI faces (Inter and JetBrains Mono),
//! optional `craft-fonts` faces embedded at build time, and on-demand OS system font fallback
//! for every other script (including Devanagari / Indic, CJK, Thai, Arabic, and Hebrew).

use std::sync::{Arc, LazyLock};

use craft_ui::fonts::{EmbeddedFace, Family, FontRef, I18nScripts, SEMIBOLD, UiFonts};
use egui::FontData;

fn craft_embedded_faces() -> &'static [EmbeddedFace] {
    static FACES: LazyLock<Vec<EmbeddedFace>> = LazyLock::new(|| {
        filmcraft_text::fonts::CRAFT_FONTS
            .iter()
            .map(|f| EmbeddedFace { family: f.family, style: f.style, scripts: f.scripts, index: 0, bytes: f.bytes, role: None })
            .collect()
    });
    &FACES
}

/// The interface fonts configuration. Characters no bundled or embedded face covers are loaded
/// on demand from installed system fonts on native builds.
pub fn ui_fonts() -> UiFonts<'static> {
    let fonts = UiFonts::new(&I18nScripts)
        .app_face("inter", FontData::from_static(filmcraft_text::fonts::INTER_REGULAR), &[FontRef::proportional()])
        .app_face("inter-medium", FontData::from_static(filmcraft_text::fonts::INTER_MEDIUM), &[FontRef::named("medium")])
        .app_face("inter-semibold", FontData::from_static(filmcraft_text::fonts::INTER_SEMIBOLD), &[FontRef::named(SEMIBOLD)])
        .app_face("jbmono", FontData::from_static(filmcraft_text::fonts::JETBRAINS_MONO_REGULAR), &[FontRef::monospace()])
        .craft_faces(craft_embedded_faces())
        .family(Family::monospace())
        .family(Family::named(SEMIBOLD).weight(600))
        .family(Family::named("medium").weight(500));
    #[cfg(not(target_arch = "wasm32"))]
    {
        fonts.on_demand(Arc::new(craft_ui::fonts::SystemCandidates))
    }
    #[cfg(target_arch = "wasm32")]
    {
        fonts.on_demand(Arc::new(craft_ui::fonts::NoCandidates))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_arch = "wasm32"))]
    use craft_ui::fonts::{FontCandidates as _, SystemCandidates};
    use craft_ui::fonts::{Sample, assert_covers};
    use egui::{Color32, FontId};

    use super::*;

    const HINDI: &str = "नमस्ते दुनिया";

    fn embeds(script: &str) -> bool {
        craft_embedded_faces().iter().any(|f| f.has_script(script))
    }

    /// With `CRAFT_FONTS_DIR` containing a Devanagari face, Hindi text is covered by the embedded
    /// craft-fonts stack without needing system font fallback.
    #[test]
    fn hindi_renders_with_craft_fonts() {
        if !embeds("Deva") {
            eprintln!("skipped: built without craft-fonts Devanagari face (set CRAFT_FONTS_DIR to run)");
            return;
        }
        assert_covers(&ui_fonts().stack(), [Sample::new("hi", "hindi", HINDI)]);
        let ctx = egui::Context::default();
        ui_fonts().install(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        ctx.fonts_mut(|f| {
            for family in crate::theme::font_families() {
                let font = FontId::new(13.0, family);
                let missing = f.layout_no_wrap("\u{fffd}".into(), font.clone(), Color32::WHITE);
                let missing_uv = missing.rows[0].glyphs[0].uv_rect;
                let galley = f.layout_no_wrap(HINDI.into(), font.clone(), Color32::WHITE);
                let glyphs: Vec<_> = galley.rows.iter().flat_map(|r| &r.glyphs).filter(|g| !g.chr.is_whitespace()).collect();
                assert!(!glyphs.is_empty(), "expected laid out glyphs in {font:?}");
                assert!(glyphs.iter().any(|g| !g.uv_rect.is_nothing() && g.uv_rect != missing_uv), "no rendered Devanagari glyphs in {font:?}");
                for glyph in glyphs {
                    assert_ne!(glyph.uv_rect, missing_uv, "missing {} in {font:?}", glyph.chr);
                }
            }
        });
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
    }

    /// Without `CRAFT_FONTS_DIR`, Hindi text resolves on demand via `SystemCandidates` and renders
    /// real glyphs instead of replacement boxes across every theme font family.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn hindi_renders_without_craft_fonts() {
        let candidates = SystemCandidates;
        let has_system_deva =
            candidates.files("Deva", None).into_iter().any(|path| std::fs::read(&path).ok().is_some_and(|bytes| candidates.covers(&bytes, 'न').is_some()));
        if !has_system_deva {
            eprintln!("SKIPPED: no installed Devanagari system font");
            return;
        }

        let fonts = UiFonts::new(&I18nScripts)
            .app_face("inter", FontData::from_static(filmcraft_text::fonts::INTER_REGULAR), &[FontRef::proportional()])
            .app_face("inter-medium", FontData::from_static(filmcraft_text::fonts::INTER_MEDIUM), &[FontRef::named("medium")])
            .app_face("inter-semibold", FontData::from_static(filmcraft_text::fonts::INTER_SEMIBOLD), &[FontRef::named(SEMIBOLD)])
            .app_face("jbmono", FontData::from_static(filmcraft_text::fonts::JETBRAINS_MONO_REGULAR), &[FontRef::monospace()])
            .family(Family::monospace())
            .family(Family::named(SEMIBOLD).weight(600))
            .family(Family::named("medium").weight(500))
            .on_demand(Arc::new(SystemCandidates));

        let ctx = egui::Context::default();
        fonts.install(&ctx);
        for _ in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for family in crate::theme::font_families() {
                    ui.label(egui::RichText::new(HINDI).font(FontId::new(13.0, family)));
                }
            });
            out.textures_delta.clear();
        }

        ctx.fonts_mut(|f| {
            for family in crate::theme::font_families() {
                let font = FontId::new(13.0, family);
                let missing = f.layout_no_wrap("\u{fffd}".into(), font.clone(), Color32::WHITE);
                let missing_uv = missing.rows[0].glyphs[0].uv_rect;
                let galley = f.layout_no_wrap(HINDI.into(), font.clone(), Color32::WHITE);
                assert!(!galley.rows.is_empty(), "expected laid out rows in {font:?}");
                let glyphs: Vec<_> = galley.rows.iter().flat_map(|r| &r.glyphs).filter(|g| !g.chr.is_whitespace()).collect();
                assert!(!glyphs.is_empty(), "expected laid out glyphs in {font:?}");
                assert!(glyphs.iter().any(|g| !g.uv_rect.is_nothing() && g.uv_rect != missing_uv), "no rendered Devanagari glyphs in {font:?}");
                for glyph in glyphs {
                    assert_ne!(glyph.uv_rect, missing_uv, "missing {} in {font:?}", glyph.chr);
                }
            }
        });
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
    }
}
