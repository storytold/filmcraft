//! Where each format's plug-ins are installed, and finding them in those folders.

use std::path::{Path, PathBuf};

use filmcraft_project::plugin::PluginFormat;

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> Option<PathBuf> {
    env_dir("HOME").or_else(|| env_dir("USERPROFILE"))
}

/// Folders listed in a path variable (`CLAP_PATH`, `LV2_PATH`, `VST3_PATH`).
fn path_var(var: &str) -> Vec<PathBuf> {
    std::env::var_os(var).map(|v| std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect()).unwrap_or_default()
}

/// The standard folders of `format` on this system, the user's first.
pub(crate) fn defaults(format: PluginFormat) -> Vec<PathBuf> {
    let home = home();
    let in_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
    let mut out: Vec<PathBuf> = Vec::new();
    match format {
        PluginFormat::Vst3 => {
            out.extend(path_var("VST3_PATH"));
            if cfg!(target_os = "macos") {
                out.extend(in_home("Library/Audio/Plug-Ins/VST3"));
                out.push("/Library/Audio/Plug-Ins/VST3".into());
            } else if cfg!(windows) {
                out.extend(env_dir("LOCALAPPDATA").map(|d| d.join("Programs").join("Common").join("VST3")));
                out.extend(env_dir("COMMONPROGRAMFILES").map(|d| d.join("VST3")));
            } else {
                out.extend(in_home(".vst3"));
                out.push("/usr/local/lib/vst3".into());
                out.push("/usr/lib/vst3".into());
            }
        }
        PluginFormat::Clap => {
            out.extend(path_var("CLAP_PATH"));
            if cfg!(target_os = "macos") {
                out.extend(in_home("Library/Audio/Plug-Ins/CLAP"));
                out.push("/Library/Audio/Plug-Ins/CLAP".into());
            } else if cfg!(windows) {
                out.extend(env_dir("LOCALAPPDATA").map(|d| d.join("Programs").join("Common").join("CLAP")));
                out.extend(env_dir("COMMONPROGRAMFILES").map(|d| d.join("CLAP")));
            } else {
                out.extend(in_home(".clap"));
                out.push("/usr/local/lib/clap".into());
                out.push("/usr/lib/clap".into());
            }
        }
        PluginFormat::Lv2 => {
            // LV2_PATH replaces the default list, as LV2 hosts do
            let listed = path_var("LV2_PATH");
            if !listed.is_empty() {
                return listed;
            }
            if cfg!(target_os = "macos") {
                out.extend(in_home("Library/Audio/Plug-Ins/LV2"));
                out.extend(in_home(".lv2"));
                out.push("/Library/Audio/Plug-Ins/LV2".into());
            } else if cfg!(windows) {
                out.extend(env_dir("APPDATA").map(|d| d.join("LV2")));
                out.extend(env_dir("COMMONPROGRAMFILES").map(|d| d.join("LV2")));
            } else {
                out.extend(in_home(".lv2"));
                out.push("/usr/local/lib/lv2".into());
                out.push("/usr/lib/lv2".into());
                out.push("/usr/lib64/lv2".into());
            }
        }
        // Audio Units are registered with the system, which finds them in these folders; the
        // host asks the system for them rather than reading the folders.
        PluginFormat::AudioUnit => {
            if cfg!(target_os = "macos") {
                out.extend(in_home("Library/Audio/Plug-Ins/Components"));
                out.push("/Library/Audio/Plug-Ins/Components".into());
            }
        }
    }
    out.dedup();
    out
}

/// How deep below a plug-in folder bundles are looked for (vendors put them in sub-folders).
const MAX_DEPTH: usize = 6;

fn extension(format: PluginFormat) -> &'static str {
    match format {
        PluginFormat::Vst3 => "vst3",
        PluginFormat::Clap => "clap",
        PluginFormat::Lv2 => "lv2",
        PluginFormat::AudioUnit => "component",
    }
}

/// The plug-in bundles (or files) of `format` in `folder` and its sub-folders, sorted, and the
/// folders that could not be read, with why (a folder that does not exist is not an error: most
/// standard folders are absent on a given computer).
///
/// Paths are absolute and canonical (links resolved; on Windows without the `\\?\` form where
/// it is not needed), so a saved scan names the same library whatever the working directory of
/// the process that reads it, and a folder reached through two links is searched once.
pub(crate) fn find(format: PluginFormat, folder: &Path) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let root = match canonical(folder) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (out, errors),
        Err(e) => {
            errors.push((folder.to_path_buf(), format!("the folder cannot be read: {e}")));
            return (out, errors);
        }
    };
    let mut visited = std::collections::HashMap::new();
    walk(format, &root, 0, &mut visited, &mut out, &mut errors);
    out.sort();
    out.dedup();
    (out, errors)
}

/// `path` absolute, with links resolved ([`filmcraft_render::plugins::canonical_path`], which a
/// saved scan's entries are checked against when read back).
pub(crate) fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    filmcraft_render::plugins::canonical_path(path)
}

/// Whether `path` is a directory. A metadata error other than a missing entry is reported.
fn is_dir_or_report(path: &Path, dir: &Path, errors: &mut Vec<(PathBuf, String)>) -> bool {
    match std::fs::metadata(path) {
        Ok(m) => m.is_dir(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            errors.push((dir.to_path_buf(), format!("{} cannot be read: {e}", path.display())));
            false
        }
    }
}

fn walk(
    format: PluginFormat,
    dir: &Path,
    depth: usize,
    visited: &mut std::collections::HashMap<PathBuf, usize>,
    out: &mut Vec<PathBuf>,
    errors: &mut Vec<(PathBuf, String)>,
) {
    // `dir` is canonical: a folder reached again (through a link) is searched again only from a shallower path (more depth left below it); never twice at the
    // same depth or deeper, which also ends link loops
    if visited.get(dir).is_some_and(|&d| d <= depth) {
        return;
    }
    visited.insert(dir.to_path_buf(), depth);
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => return errors.push((dir.to_path_buf(), format!("the folder cannot be read: {e}"))),
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for e in entries {
        match e {
            Ok(e) => paths.push(e.path()),
            Err(e) => errors.push((dir.to_path_buf(), format!("the folder cannot be read in full: {e}"))),
        }
    }
    paths.sort();
    for path in paths {
        let is_bundle = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension(format)));
        if is_bundle {
            // an LV2 bundle is a folder; VST3 and CLAP plug-ins are a bundle folder or one file
            if format != PluginFormat::Lv2 || is_dir_or_report(&path, dir, errors) {
                out.push(canonical(&path).unwrap_or(path));
            }
        } else if is_dir_or_report(&path, dir, errors)
            && depth < MAX_DEPTH
            && let Ok(sub) = canonical(&path)
        {
            walk(format, &sub, depth + 1, visited, out, errors);
        }
    }
}

/// A plug-in binary as it is on disk now (size, modification time): a loaded module whose binary
/// no longer matches is an old version, which only a restart replaces (plug-in code is never
/// unloaded).
pub(crate) fn identity(binary: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(binary).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// [`identity`] as [`filmcraft_render::plugins::PluginHost::executable_identity`] gives it.
pub(crate) fn identity_for_key(binary: &Path, id: Option<(u64, std::time::SystemTime)>) -> Option<(String, u64, u128)> {
    let (len, time) = id?;
    let nanos = time.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    Some((binary.to_string_lossy().into_owned(), len, nanos))
}

/// The error for a binary that changed since it was loaded.
pub(crate) fn changed_since_loaded(binary: &Path) -> String {
    format!("{} changed since FilmCraft loaded it; restart FilmCraft to use the new version", binary.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_in_vendor_sub_folders_are_found_and_not_entered() {
        let root = std::env::temp_dir().join(format!("fc-plugin-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Vendor/Fx.vst3/Contents/inner.vst3")).unwrap();
        std::fs::create_dir_all(root.join("Other.lv2")).unwrap();
        std::fs::write(root.join("Single.vst3"), b"").unwrap();
        // what the search returns is canonical: so are the expected paths (a linked temp folder)
        let root = canonical(&root).unwrap();
        let vst3 = find(PluginFormat::Vst3, &root).0;
        assert!(vst3.contains(&root.join("Vendor/Fx.vst3")));
        assert!(vst3.contains(&root.join("Single.vst3")));
        assert!(!vst3.iter().any(|p| p.ends_with("inner.vst3")), "a bundle is not searched inside");
        assert_eq!(find(PluginFormat::Lv2, &root).0, vec![root.join("Other.lv2")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_is_reported_and_a_missing_one_is_not() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("fc-plugin-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Locked Vendor")).unwrap();
        let root = canonical(&root).unwrap();
        let locked = root.join("Locked Vendor");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable_anyway = std::fs::read_dir(&locked).is_ok(); // running as root
        let (_, errors) = find(PluginFormat::Vst3, &root);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable_anyway {
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].0, locked);
        }
        assert!(find(PluginFormat::Vst3, &root.join("absent")).1.is_empty(), "a folder that is not there is no error");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_whose_metadata_cannot_be_read_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("fc-plugin-nosearch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Listed/Fx.lv2")).unwrap();
        std::fs::create_dir_all(root.join("Listed/Vendor")).unwrap();
        let root = canonical(&root).unwrap();
        let listed = root.join("Listed");
        // readable but not searchable: the names are listed, what they are cannot be asked
        std::fs::set_permissions(&listed, std::fs::Permissions::from_mode(0o444)).unwrap();
        let searchable_anyway = std::fs::metadata(listed.join("Vendor")).is_ok(); // running as root
        let (found, errors) = find(PluginFormat::Lv2, &root);
        std::fs::set_permissions(&listed, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !searchable_anyway {
            assert!(found.is_empty(), "{found:?}");
            assert_eq!(errors.len(), 2, "{errors:?}");
            assert!(errors.iter().all(|e| e.0 == listed), "{errors:?}");
            assert!(errors[0].1.contains("Fx.lv2"), "{errors:?}");
            assert!(errors[1].1.contains("Vendor"), "{errors:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_a_parent_does_not_repeat_the_search() {
        let root = std::env::temp_dir().join(format!("fc-plugin-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Vendor/Fx.lv2")).unwrap();
        std::os::unix::fs::symlink(&root, root.join("Vendor/again")).unwrap();
        std::os::unix::fs::symlink(root.join("Vendor"), root.join("alias")).unwrap();
        let (found, _) = find(PluginFormat::Lv2, &root.join("alias/again"));
        let canonical_root = canonical(&root).unwrap();
        assert_eq!(found, vec![canonical_root.join("Vendor/Fx.lv2")], "one canonical path, found once");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_first_reached_through_a_deep_link_is_searched_again_from_its_own_path() {
        let root = std::env::temp_dir().join(format!("fc-plugin-depth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("z-real/Nested/Gain.lv2")).unwrap();
        // `a/b/c/d/e/alias` sorts first and reaches `z-real` with no depth left for `Nested`
        std::fs::create_dir_all(root.join("a/b/c/d/e")).unwrap();
        std::os::unix::fs::symlink(root.join("z-real"), root.join("a/b/c/d/e/alias")).unwrap();
        let (found, _) = find(PluginFormat::Lv2, &root);
        let real = canonical(&root).unwrap().join("z-real/Nested/Gain.lv2");
        assert_eq!(found, vec![real]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
