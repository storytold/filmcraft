//! The executable inside a macOS plug-in bundle. Plain file reading, so it is tested everywhere.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Most of an `Info.plist` that is read.
const MAX_PLIST: u64 = 1 << 20;

/// The binary of the bundle folder `bundle`: the one its `Info.plist` names
/// (`CFBundleExecutable`), else the one named like the bundle, else the only file in
/// `Contents/MacOS`. When none of these is there, the one named like the bundle (it then fails to
/// load, with that path).
pub(crate) fn macos_executable(bundle: &Path) -> PathBuf {
    let dir = bundle.join("Contents").join("MacOS");
    let by_name = dir.join(bundle.file_stem().unwrap_or_default());
    if let Some(named) = declared(bundle).map(|n| dir.join(n)).filter(|p| p.is_file()) {
        return named;
    }
    if by_name.is_file() {
        return by_name;
    }
    only_file(&dir).unwrap_or(by_name)
}

/// `CFBundleExecutable` of an XML `Info.plist` (a binary one is left to the other rules), when it
/// is a plain file name: never a path that could lead out of the bundle.
fn declared(bundle: &Path) -> Option<String> {
    let file = std::fs::File::open(bundle.join("Contents").join("Info.plist")).ok()?;
    let mut text = String::new();
    file.take(MAX_PLIST).read_to_string(&mut text).ok()?;
    let (_, after) = text.split_once("<key>CFBundleExecutable</key>")?;
    let (name, _) = after.trim_start().strip_prefix("<string>")?.split_once("</string>")?;
    // (`&amp;` last, so that it does not make another entity)
    let name = name.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
    let mut parts = Path::new(&name).components();
    let plain = matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) && !name.contains('/');
    plain.then_some(name)
}

/// The one file in `dir` (hidden files apart), `None` when there are none or several.
fn only_file(dir: &Path) -> Option<PathBuf> {
    let mut files = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
    let first = files.next()?;
    files.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(name: &str, plist: Option<&str>, files: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("fc-bundle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let b = root.join("Test Gain 2.vst3");
        std::fs::create_dir_all(b.join("Contents/MacOS")).unwrap();
        for f in files {
            std::fs::write(b.join("Contents/MacOS").join(f), b"").unwrap();
        }
        if let Some(exe) = plist {
            let text = format!("<plist><dict>\n\t<key>CFBundleExecutable</key>\n\t<string>{exe}</string>\n</dict></plist>\n");
            std::fs::write(b.join("Contents/Info.plist"), text).unwrap();
        }
        b
    }

    fn found(b: &Path) -> String {
        let exe = macos_executable(b);
        assert!(exe.starts_with(b.join("Contents/MacOS")), "{}", exe.display());
        exe.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn the_plist_names_the_executable_of_a_bundle_named_otherwise() {
        assert_eq!(found(&bundle("plist", Some("TestGain"), &["TestGain", "helper"])), "TestGain");
        assert_eq!(found(&bundle("entity", Some("A &amp; B"), &["A & B", "helper"])), "A & B");
    }

    #[test]
    fn without_a_usable_plist_the_name_or_the_only_file_serves() {
        assert_eq!(found(&bundle("named", None, &["Test Gain 2", "helper"])), "Test Gain 2");
        assert_eq!(found(&bundle("only", None, &["TestGain", ".DS_Store"])), "TestGain");
        assert_eq!(found(&bundle("stale", Some("Gone"), &["TestGain"])), "TestGain");
        assert_eq!(found(&bundle("several", None, &["one", "two"])), "Test Gain 2", "no guess among several");
    }

    #[test]
    fn a_plist_cannot_name_a_file_outside_the_bundle() {
        for (i, evil) in ["../../../evil", "/bin/sh", ".."].iter().enumerate() {
            let b = bundle(&format!("outside-{i}"), Some(evil), &["TestGain"]);
            std::fs::write(b.parent().unwrap().join("evil"), b"").unwrap();
            assert_eq!(found(&b), "TestGain", "{evil}");
        }
    }
}
