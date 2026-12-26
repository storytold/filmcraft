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

/// The plug-in bundles (or files) of `format` in `folder` and its sub-folders, sorted.
pub(crate) fn find(format: PluginFormat, folder: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(format, folder, 0, &mut out);
    out.sort();
    out.dedup();
    out
}

fn walk(format: PluginFormat, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        let is_bundle = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension(format)));
        if is_bundle {
            // an LV2 bundle is a folder; VST3 and CLAP plug-ins are a bundle folder or one file
            if format != PluginFormat::Lv2 || path.is_dir() {
                out.push(path);
            }
        } else if path.is_dir() && depth < MAX_DEPTH {
            walk(format, &path, depth + 1, out);
        }
    }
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
        let vst3 = find(PluginFormat::Vst3, &root);
        assert!(vst3.contains(&root.join("Vendor/Fx.vst3")));
        assert!(vst3.contains(&root.join("Single.vst3")));
        assert!(!vst3.iter().any(|p| p.ends_with("inner.vst3")), "a bundle is not searched inside");
        assert_eq!(find(PluginFormat::Lv2, &root), vec![root.join("Other.lv2")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
