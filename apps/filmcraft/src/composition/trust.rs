//! A project may refer to a composition but cannot authorize external reads,
//! expressions or plug-ins. Authorization belongs to the desktop profile.
use filmcraft_engine::compositions::Confirm;
use filmcraft_media::reader::read_regular_file_bounded;
use filmcraft_ui_egui::i18n::{I18N, lang};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const PROJECT_LIMIT: u64 = effectcraft_linked_render::DESKTOP_PROJECT_BYTES as u64;

struct Grant {
    path: PathBuf,
    file: PathBuf,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Grant {
    fn new(root: &Path, path: &Path) -> Option<Self> {
        let path = path.canonicalize().ok()?;
        let key = digest(path.to_str()?.as_bytes());
        Some(Self { path, file: root.join(format!("{key}.sha256")) })
    }

    fn saved(&self) -> Option<String> {
        if !self.file.symlink_metadata().ok()?.is_file() {
            return None;
        }
        String::from_utf8(read_regular_file_bounded(&self.file, 64).ok()?).ok()
    }

    fn verified(self) -> Option<(PathBuf, Vec<u8>)> {
        let expected = self.saved()?;
        let bytes = read_regular_file_bounded(&self.path, PROJECT_LIMIT).ok()?;
        (expected == digest(&bytes)).then_some((self.path, bytes))
    }

    fn remember(&self, expected: &str) -> Result<(), String> {
        let data = read_regular_file_bounded(&self.path, PROJECT_LIMIT).map_err(|e| e.to_string())?;
        if digest(&data) != expected {
            return Err(I18N.t(lang(), "The EffectCraft project changed. Select it again.").to_owned());
        }
        std::fs::create_dir_all(self.file.parent().ok_or("missing profile directory")?).map_err(|e| e.to_string())?;
        filmcraft_format::atomic_write_no_follow(&self.file, expected.as_bytes()).map_err(|e| e.to_string())
    }
}

/// EC compares these exact bytes with what it parses. Its media root must
/// also be the granted canonical location, not the caller's possibly aliased path.
pub(super) fn verified(path: &Path) -> Option<(PathBuf, Vec<u8>)> {
    Grant::new(filmcraft::composition_grants()?, path)?.verified()
}

/// Only invoked by an interactive Import or Replace Footage. A native prompt
/// keeps consent outside the scriptable fields of the composition picker.
pub(super) fn confirmation(path: &Path, bytes: &[u8]) -> Option<Confirm> {
    let grant = Grant::new(filmcraft::composition_grants()?, path)?;
    let expected = digest(bytes);
    let original = path.to_owned();
    Some(Box::new(move || {
        if original.canonicalize().ok().as_ref() != Some(&grant.path) {
            return Err(I18N.t(lang(), "The EffectCraft project changed. Select it again.").to_owned());
        }
        if grant.saved().as_deref() != Some(&expected) {
            let question = I18N.t(lang(), "Trust this saved version of the EffectCraft project?");
            let details = I18N.t(lang(), "Yes allows external files, expressions and installed effects, including enabled helpers. No keeps rendering restricted to the project folder and built-in effects.");
            let reply = MessageDialog::new()
                .set_title("FilmCraft")
                .set_level(MessageLevel::Warning)
                .set_buttons(MessageButtons::YesNoCancel)
                .set_description(format!("{question}\n\n{}\n\n{details}", grant.path.display()))
                .show();
            match reply {
                MessageDialogResult::Yes => grant.remember(&expected)?,
                MessageDialogResult::No => return Ok(()),
                _ => return Err(I18N.t(lang(), "Import cancelled.").to_owned()),
            }
        }
        offer_helpers()
    }))
}

fn offer_helpers() -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SCANNED: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("EFFECTCRAFT_HELPERS").is_some_and(|s| s == "1") || SCANNED.load(Ordering::Acquire) {
        return Ok(());
    }
    let reply = MessageDialog::new()
        .set_title("FilmCraft")
        .set_level(MessageLevel::Warning)
        .set_buttons(MessageButtons::YesNo)
        .set_description(
            I18N.t(lang(), "Scan for Effect Helpers? This starts installed native helper programs for this session. Choose No to continue without them."),
        )
        .show();
    if reply == MessageDialogResult::Yes {
        effectcraft_linked_render::scan_desktop_helpers()?;
        SCANNED.store(true, Ordering::Release);
    }
    Ok(())
}

#[test]
fn only_the_exact_confirmed_file_and_profile_grant_access() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let profile = dir.path().join("trusted-compositions");
    let path = dir.path().join("title.ecproj");
    let other = dir.path().join("copy.ecproj");
    let shown = b"shown";
    std::fs::write(&path, shown)?;
    std::fs::write(&other, shown)?;
    let grant = || Grant::new(&profile, &path).unwrap();
    assert!(grant().verified().is_none());
    grant().remember(&digest(shown))?;
    assert_eq!(grant().verified(), Some((path.canonicalize()?, shown.to_vec())));
    assert!(Grant::new(&profile, &other).unwrap().verified().is_none());
    assert!(Grant::new(dir.path(), &path).unwrap().verified().is_none());
    std::fs::write(&path, b"other")?;
    assert!(grant().verified().is_none());
    assert!(grant().remember(&digest(shown)).is_err());
    grant().remember(&digest(b"other"))?;
    assert!(grant().verified().is_some());
    Ok(())
}
