//! FilmCraft-specific nightly profile isolation spec for `craft-nightly`.

use std::ffi::OsString;
use std::path::PathBuf;

use craft_nightly::AppProfileSpec;

pub const APP_ID: &str = "botanical";
pub const DISPLAY_NAME: &str = "Botanical";
pub const STABLE_DIR_NAMES: &[&str] = &["botanical", "Botanical"];
pub const FORBIDDEN_ENV_VARS: &[&str] = &["FILMCRAFT_DATA_DIR"];
/// The portable marker `filmcraft_engine::autosave` looks for beside the executable.
pub const PORTABLE_MARKERS: &[&str] = &["portable.txt"];
/// Folders that must remain directories inside the profile root.
pub const FOLDER_ONLY_ENTRIES: &[&str] = &["Recovery", "Logs", "Media Cache"];

/// Builds the FilmCraft [`AppProfileSpec`] using the current process environment.
pub fn app_profile_spec() -> AppProfileSpec {
    app_profile_spec_with_env(|key| std::env::var_os(key))
}

/// Builds the FilmCraft [`AppProfileSpec`] using an injected environment lookup.
pub fn app_profile_spec_with_env(env: impl Fn(&str) -> Option<OsString>) -> AppProfileSpec {
    AppProfileSpec {
        app_id: APP_ID,
        display_name: DISPLAY_NAME,
        stable_dir_names: STABLE_DIR_NAMES,
        stable_package_id: filmcraft_ui_egui::os_window::APP_ID,
        nightly_package_id: filmcraft_ui_egui::os_window::NIGHTLY_PACKAGE_ID,
        profile_root_env: None,
        forbidden_env_vars: FORBIDDEN_ENV_VARS,
        portable_markers: PORTABLE_MARKERS,
        folder_only_entries: FOLDER_ONLY_ENTRIES,
        extra_forbidden_roots: extra_forbidden_roots(&env),
    }
}

fn non_empty_abs_env(env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    let value = env(key)?;
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

fn extra_forbidden_roots(env: &impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut roots = Vec::new();
        // The MSI's default per-user and per-machine folders (install-policy.wxi).
        let local =
            non_empty_abs_env(env, "LOCALAPPDATA").or_else(|| non_empty_abs_env(env, "USERPROFILE").map(|profile| profile.join("AppData").join("Local")));
        if let Some(local) = local {
            roots.push(local.join("Programs").join("Botanical"));
        }
        for key in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = non_empty_abs_env(env, key) {
                roots.push(base.join("Botanical"));
            }
        }
        roots
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut roots = vec![PathBuf::from("/usr/bin/botanical"), PathBuf::from("/usr/local/bin/botanical"), PathBuf::from("/opt/botanical")];
        let home = non_empty_abs_env(env, "HOME");
        let data = non_empty_abs_env(env, "XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
        if let Some(data) = data {
            // Dev builds write a desktop entry and its hicolor icons into the XDG data dir
            // (apps/botanical/src/dev_icon.rs); a Nightly profile is never inside them.
            roots.push(data.join("applications").join("io.github.aryank1511.botanical.desktop"));
            roots.push(data.join("icons").join("hicolor"));
        }
        if let Some(home) = home {
            roots.push(home.join(".var/app/io.github.aryank1511.botanical"));
        }
        roots
    }

    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![PathBuf::from("/Applications/Botanical.app")];
        if let Some(home) = non_empty_abs_env(env, "HOME") {
            let library = home.join("Library");
            roots.push(library.join("Preferences/io.github.aryank1511.botanical.plist"));
            roots.push(library.join("Saved Application State/io.github.aryank1511.botanical.savedState"));
            roots.push(home.join("Applications/Botanical.app"));
        }
        roots
    }

    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = env;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use craft_nightly::{ProfileError, validate_and_prepare_root};

    use super::{
        APP_ID, DISPLAY_NAME, FOLDER_ONLY_ENTRIES, FORBIDDEN_ENV_VARS, PORTABLE_MARKERS, STABLE_DIR_NAMES, app_profile_spec_with_env, extra_forbidden_roots,
    };

    struct TempDir {
        root: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = loop {
                let candidate = std::env::temp_dir().join(format!("filmcraft-profile-policy-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
                match std::fs::create_dir(&candidate) {
                    Ok(()) => break std::fs::canonicalize(candidate).unwrap(),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create owned fixture: {error}"),
                }
            };
            Self { root }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn failed_profile_preparation_does_not_start_with_stable() {
        let tmp = TempDir::new();
        let root = tmp.root.join("not-a-directory");
        std::fs::write(&root, b"an ordinary file").unwrap();
        let argv = craft_nightly::launch_arguments(&root, &[]);
        let result = crate::launch_profile::prepare_launch(craft_nightly::BuildFlavor::NightlyV1, argv);
        assert!(matches!(result, Err(ProfileError::NotADirectory(_))));
        assert_eq!(std::fs::read(&root).unwrap(), b"an ordinary file");
    }

    #[test]
    fn spec_preserves_filmcraft_security_fence_parameters() {
        let spec = app_profile_spec_with_env(|key| match key {
            "HOME" | "LOCALAPPDATA" => Some(OsString::from("")),
            "XDG_DATA_HOME" | "ProgramFiles" => Some(OsString::from("relative/path")),
            _ => None,
        });
        assert_eq!(spec.app_id, APP_ID);
        assert_eq!(spec.display_name, DISPLAY_NAME);
        assert_eq!(spec.stable_dir_names, STABLE_DIR_NAMES);
        assert_eq!(spec.stable_package_id, filmcraft_ui_egui::os_window::APP_ID);
        assert_eq!(spec.nightly_package_id, filmcraft_ui_egui::os_window::NIGHTLY_PACKAGE_ID);
        assert_eq!(spec.profile_root_env, None);
        assert_eq!(spec.forbidden_env_vars, FORBIDDEN_ENV_VARS);
        assert_eq!(spec.portable_markers, PORTABLE_MARKERS);
        assert_eq!(spec.folder_only_entries, FOLDER_ONLY_ENTRIES);
    }

    #[test]
    fn extra_forbidden_roots_cover_platform_install_and_stable_artifacts() {
        let fixture = TempDir::new();
        let mut env: BTreeMap<String, OsString> = BTreeMap::new();
        let home = fixture.root.join("home");
        env.insert("HOME".into(), home.clone().into_os_string());
        env.insert("XDG_DATA_HOME".into(), fixture.root.join("xdg-data").into_os_string());
        env.insert("LOCALAPPDATA".into(), fixture.root.join("local").into_os_string());
        env.insert("ProgramFiles".into(), fixture.root.join("pf").into_os_string());
        env.insert("ProgramW6432".into(), fixture.root.join("pf64").into_os_string());
        env.insert("ProgramFiles(x86)".into(), fixture.root.join("pf86").into_os_string());

        let roots = extra_forbidden_roots(&|key| env.get(key).cloned());

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            assert!(roots.contains(&PathBuf::from("/usr/bin/botanical")));
            assert!(roots.contains(&PathBuf::from("/usr/local/bin/botanical")));
            assert!(roots.contains(&PathBuf::from("/opt/botanical")));
            assert!(roots.contains(&fixture.root.join("xdg-data/applications/io.github.aryank1511.botanical.desktop")));
            assert!(roots.contains(&fixture.root.join("xdg-data/icons/hicolor")));
            assert!(roots.contains(&home.join(".var/app/io.github.aryank1511.botanical")));
        }

        #[cfg(target_os = "macos")]
        {
            assert!(roots.contains(&PathBuf::from("/Applications/Botanical.app")));
            assert!(roots.contains(&home.join("Applications/Botanical.app")));
            assert!(roots.contains(&home.join("Library/Preferences/io.github.aryank1511.botanical.plist")));
            assert!(roots.contains(&home.join("Library/Saved Application State/io.github.aryank1511.botanical.savedState")));
        }

        #[cfg(target_os = "windows")]
        {
            assert!(roots.contains(&fixture.root.join("local/Programs/ArtCraft/Botanical")));
            assert!(roots.contains(&fixture.root.join("pf/ArtCraft/Botanical")));
            assert!(roots.contains(&fixture.root.join("pf64/ArtCraft/Botanical")));
            assert!(roots.contains(&fixture.root.join("pf86/ArtCraft/Botanical")));
        }
    }

    #[test]
    fn nightly_profile_validates_hardens_and_reopens_with_settings_and_folders() {
        let fixture = TempDir::new();
        let private = fixture.root.join("nightly-profile");
        let spec = app_profile_spec_with_env(|_| None);

        let confirmed = validate_and_prepare_root(&private, &spec).unwrap();
        assert_eq!(confirmed, private);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&confirmed).unwrap().permissions().mode() & 0o777, 0o700);
        }

        for name in ["preferences.json", "workspaces.json", "nightly-session.lock", "nightly-session.json"] {
            std::fs::write(confirmed.join(name), b"saved profile data").unwrap();
        }
        for name in FOLDER_ONLY_ENTRIES {
            std::fs::create_dir(confirmed.join(name)).unwrap();
        }
        assert_eq!(validate_and_prepare_root(&private, &spec).unwrap(), private);

        for name in FOLDER_ONLY_ENTRIES {
            let path = confirmed.join(name);
            std::fs::remove_dir(&path).unwrap();
            std::fs::write(&path, b"not a directory").unwrap();
            assert!(matches!(validate_and_prepare_root(&private, &spec), Err(ProfileError::ExpectedDirectoryEntry(_))), "{name} must stay a directory");
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
    }

    #[test]
    fn extra_forbidden_roots_refuse_overlapping_profiles() {
        let fixture = TempDir::new();
        let forbidden = fixture.root.join("forbidden-install");
        let mut spec = app_profile_spec_with_env(|_| None);
        spec.extra_forbidden_roots.push(forbidden.clone());

        let result = validate_and_prepare_root(&forbidden.join("nightly"), &spec);
        assert!(matches!(result, Err(ProfileError::ForbiddenRootOverlap { .. })));
        assert!(!forbidden.exists());
    }
}
