//! Publishes the web build's served interface fonts into `<dist>/fonts/ui/` using the same
//! `craft_fonts_build::Embed::serve` and selection rule (`crates/text/build/served_faces.rs`)
//! that `crates/text/build.rs` uses to emit `SERVED_FONTS`.
//!
//! A no-op when `CRAFT_FONTS_DIR` is unset or empty. Respects `CRAFT_FONTS_REQUIRED`.
//!
//! [`stage_chinese`] copies the one Simplified Chinese face the app fetches by name, next to the
//! wasm (not under `fonts/ui/`): the web build keeps CJK faces out of the served set.

use std::path::{Path, PathBuf};

#[path = "../../crates/text/build/served_faces.rs"]
mod served_faces;

/// Publish served interface fonts from `CRAFT_FONTS_DIR` (if set) into `dist/fonts/ui/`.
pub fn stage(root: &Path, dist: &Path) -> Result<usize, String> {
    let dir = std::env::var_os("CRAFT_FONTS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    stage_from(root, dir.as_deref(), dist, None)
}

fn stage_from(root: &Path, craft_fonts: Option<&Path>, dist: &Path, required: Option<bool>) -> Result<usize, String> {
    let Some(dir) = craft_fonts else { return Ok(0) };
    let dir = if dir.is_absolute() { dir.to_path_buf() } else { root.join(dir) };
    // The generated table is discarded here; crates/text/build.rs writes the one compiled into the app.
    let scratch = tempfile::Builder::new().prefix("filmcraft-web-fonts-").tempdir().map_err(|e| format!("scratch folder: {e}"))?;
    let embed = craft_fonts_build::Embed::new().dir(dir);
    let embed = match required {
        Some(req) => embed.required(req),
        None => embed,
    };
    let dest = dist.join(served_faces::SERVED_URL);
    let served = embed
        .filter(|f| {
            let scripts: Vec<&str> = f.scripts.iter().map(String::as_str).collect();
            served_faces::is_served_face(&f.family, &f.style, &scripts)
        })
        .serve(&dest, served_faces::SERVED_URL)
        .write(scratch.path().join("served.rs"))
        .map_err(|e| e.to_string())?;
    if !served.is_empty() {
        println!("web-fonts: published {} interface font(s) into {}", served.len(), dest.display());
    }
    Ok(served.len())
}

/// The Simplified Chinese face's family in craft-fonts' `fonts/manifest.txt`.
const CHINESE_FAMILY: &str = "Noto Sans CJK SC";

/// Where the web build's Simplified Chinese face goes, beside the wasm; the app fetches this name
/// (`apps/filmcraft-web`). The licence file sits beside it.
pub const CHINESE_FILE: &str = "filmcraft-cjk-sc.otf";

/// Copy the Simplified Chinese face from `CRAFT_FONTS_DIR` (if set) to `dist/filmcraft-cjk-sc.otf`,
/// with its licence. The face is the `Noto Sans CJK SC` Regular row of the manifest, found by its
/// script (`Hans`) and not hard-coded to a path. It is neither embedded in the wasm nor listed in
/// `fonts/ui/` (the CJK faces are kept out of the served set), so the app fetches it only when
/// Chinese is chosen. Returns whether a file was copied.
pub fn stage_chinese(root: &Path, dist: &Path) -> Result<bool, String> {
    let dir = std::env::var_os("CRAFT_FONTS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    stage_chinese_from(root, dir.as_deref(), dist)
}

fn stage_chinese_from(root: &Path, craft_fonts: Option<&Path>, dist: &Path) -> Result<bool, String> {
    let Some(dir) = craft_fonts else { return Ok(false) };
    let dir = if dir.is_absolute() { dir.to_path_buf() } else { root.join(dir) };
    let manifest = dir.join("fonts/manifest.txt");
    let text = std::fs::read_to_string(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let entries = craft_fonts_build::parse_manifest(&text).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let face = entries
        .iter()
        .find(|e| e.family == CHINESE_FAMILY && e.style == "Regular" && e.has_script("Hans"))
        .ok_or_else(|| format!("{CHINESE_FAMILY} Regular (Hans) is not in {}", manifest.display()))?;
    std::fs::create_dir_all(dist).map_err(|e| format!("{}: {e}", dist.display()))?;
    let copy = |from: &str, to: &str| std::fs::copy(dir.join(from), dist.join(to)).map_err(|e| format!("copying {from}: {e}"));
    copy(face.file.as_str(), CHINESE_FILE)?;
    copy(face.licence_file.as_str(), "filmcraft-cjk-sc.LICENSE.txt")?;
    println!("web-fonts: published {CHINESE_FAMILY} as {}", dist.join(CHINESE_FILE).display());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_the_manifest_chinese_face_as_a_static_asset() {
        let tmp = tempfile::Builder::new().prefix("xtask-filmcraft-web-chinese-").tempdir().unwrap();
        let dir = tmp.path().join("craft-fonts");
        std::fs::create_dir_all(dir.join("fonts/cjk-sc")).unwrap();
        std::fs::create_dir_all(dir.join("fonts/jp")).unwrap();
        std::fs::write(dir.join("fonts/cjk-sc/NotoSansCJKsc-Regular.otf"), b"chinese font").unwrap();
        std::fs::write(dir.join("fonts/cjk-sc/OFL.txt"), b"chinese licence").unwrap();
        std::fs::write(dir.join("fonts/jp/BIZUDPGothic-Regular.ttf"), b"japanese font").unwrap();
        std::fs::write(
            dir.join("fonts/manifest.txt"),
            concat!(
                "# family | style | file | scripts | licence | licence file | sha256 | source\n",
                "BIZ UDPGothic | Regular | fonts/jp/BIZUDPGothic-Regular.ttf | Jpan,Latn | OFL-1.1 | fonts/jp/OFL.txt |  | https://example.invalid\n",
                "Noto Sans CJK SC | Regular | fonts/cjk-sc/NotoSansCJKsc-Regular.otf | Hans,Latn | OFL-1.1 | fonts/cjk-sc/OFL.txt |  | https://example.invalid\n",
            ),
        )
        .unwrap();

        let site = tmp.path().join("dist");
        assert!(stage_chinese_from(tmp.path(), Some(&dir), &site).unwrap());
        assert_eq!(std::fs::read(site.join(CHINESE_FILE)).unwrap(), b"chinese font");
        assert_eq!(std::fs::read(site.join("filmcraft-cjk-sc.LICENSE.txt")).unwrap(), b"chinese licence");
        assert!(!site.join("fonts/ui").exists(), "the Chinese face is a static asset, not a served face");
        assert!(!site.join("BIZUDPGothic-Regular.ttf").exists(), "only the Chinese row is copied");

        let unset = tmp.path().join("unset");
        assert!(!stage_chinese_from(tmp.path(), None, &unset).unwrap());
        assert!(!unset.exists());
    }

    #[test]
    fn a_manifest_without_the_chinese_face_is_an_error() {
        let tmp = tempfile::Builder::new().prefix("xtask-filmcraft-web-no-chinese-").tempdir().unwrap();
        let dir = tmp.path().join("craft-fonts");
        std::fs::create_dir_all(dir.join("fonts")).unwrap();
        std::fs::write(
            dir.join("fonts/manifest.txt"),
            "BIZ UDPGothic | Regular | fonts/jp/BIZUDPGothic-Regular.ttf | Jpan,Latn | OFL-1.1 | fonts/jp/OFL.txt |  | x\n",
        )
        .unwrap();
        assert!(stage_chinese_from(tmp.path(), Some(&dir), &tmp.path().join("dist")).unwrap_err().contains("Noto Sans CJK SC"));
    }

    #[test]
    fn publishes_indic_and_fallback_faces_only_under_fonts_ui() {
        let tmp = tempfile::Builder::new().prefix("xtask-filmcraft-web-fonts-").tempdir().unwrap();
        let dir = tmp.path().join("craft-fonts");
        std::fs::create_dir_all(dir.join("fonts/deva")).unwrap();
        std::fs::create_dir_all(dir.join("fonts/gujr")).unwrap();
        std::fs::create_dir_all(dir.join("fonts/jp")).unwrap();
        std::fs::write(dir.join("fonts/deva/NotoSansDevanagari-Regular.ttf"), b"deva font").unwrap();
        std::fs::write(dir.join("fonts/deva/OFL.txt"), b"deva licence").unwrap();
        std::fs::write(dir.join("fonts/gujr/NotoSansGujarati.ttf"), b"gujr font").unwrap();
        std::fs::write(dir.join("fonts/gujr/OFL.txt"), b"gujr licence").unwrap();
        std::fs::write(dir.join("fonts/jp/BIZUDPGothic-Regular.ttf"), b"jp font").unwrap();
        std::fs::write(dir.join("fonts/jp/OFL.txt"), b"jp licence").unwrap();
        std::fs::write(
            dir.join("fonts/manifest.txt"),
            concat!(
                "# family | style | file | scripts | licence | licence file | sha256 | source\n",
                "Noto Sans Devanagari | Regular | fonts/deva/NotoSansDevanagari-Regular.ttf | Deva | OFL-1.1 | fonts/deva/OFL.txt |  | https://example.invalid\n",
                "Noto Sans Gujarati | Regular | fonts/gujr/NotoSansGujarati.ttf | Gujr | OFL-1.1 | fonts/gujr/OFL.txt |  | https://example.invalid\n",
                "BIZ UDPGothic | Regular | fonts/jp/BIZUDPGothic-Regular.ttf | Jpan,Latn | OFL-1.1 | fonts/jp/OFL.txt |  | https://example.invalid\n",
            ),
        )
        .unwrap();

        let site = tmp.path().join("dist");
        let count = stage_from(tmp.path(), Some(&dir), &site, Some(false)).unwrap();
        assert_eq!(count, 2);
        assert_eq!(std::fs::read(site.join("fonts/ui/deva/NotoSansDevanagari-Regular.ttf")).unwrap(), b"deva font");
        assert_eq!(std::fs::read(site.join("fonts/ui/deva/OFL.txt")).unwrap(), b"deva licence");
        assert_eq!(std::fs::read(site.join("fonts/ui/gujr/NotoSansGujarati.ttf")).unwrap(), b"gujr font");
        assert_eq!(std::fs::read(site.join("fonts/ui/gujr/OFL.txt")).unwrap(), b"gujr licence");
        assert!(!site.join("fonts/ui/jp/BIZUDPGothic-Regular.ttf").exists(), "embedded CJK face must not be copied to fonts/ui/");

        let empty_site = tmp.path().join("empty");
        assert_eq!(stage_from(tmp.path(), None, &empty_site, Some(false)).unwrap(), 0);
        assert!(!empty_site.exists());
    }
}
