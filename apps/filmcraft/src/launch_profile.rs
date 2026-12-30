//! Nightly-v1 bootstrap powered by `craft-nightly`. Selected before logging, updates, fonts or
//! saved state. Direct nightly launches self-isolate into `craft::nightly::canonical_profile_root`
//! while preserving user arguments; stable launches retain their original arguments and directory
//! policy.

use std::ffi::OsString;
use std::path::Path;

pub use craft::nightly::{BuildFlavor, Launch, Profile, ProfileError, StartupOptions};

pub fn current() -> &'static Profile {
    craft::nightly::current().unwrap_or(&Profile::Stable)
}

pub fn prepare_launch(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    let spec = crate::profile_root::app_profile_spec();
    craft::nightly::prepare_launch(flavor, &spec, args, &StartupOptions::default())
}

pub fn launch_arguments(root: &Path, user_args: &[OsString]) -> Vec<OsString> {
    craft::nightly::launch_arguments(root, user_args)
}

#[cfg(test)]
pub fn parse_startup(flavor: BuildFlavor, args: impl IntoIterator<Item = OsString>) -> Result<Launch, ProfileError> {
    let spec = crate::profile_root::app_profile_spec();
    craft::nightly::parse_startup(flavor, &spec, args, &StartupOptions::default())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use craft::nightly::{NIGHTLY_V1_CONTRACT, ProfileError, canonical_profile_root};

    use super::{BuildFlavor, Profile, current, launch_arguments, parse_startup};

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn absolute() -> &'static str {
        if cfg!(windows) { r"C:\NightlyData\profiles\filmcraft" } else { "/nightly-data/profiles/filmcraft" }
    }

    fn nightly() -> Vec<OsString> {
        args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--"])
    }

    #[test]
    fn direct_nightly_launch_self_isolates_into_canonical_root_and_preserves_args() {
        let expected_root = canonical_profile_root(crate::profile_root::APP_ID).unwrap();
        let launch = parse_startup(BuildFlavor::NightlyV1, args(&["--empty", "cut.fcproj"])).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(expected_root));
        assert!(launch.profile.is_nightly());
        assert_eq!(launch.passthrough_args, args(&["--empty", "cut.fcproj"]));
        assert!(launch.leading_flags.is_empty());
        assert!(!launch.is_version_query());
    }

    #[test]
    fn internal_graphics_retry_preserves_the_nightly_root_and_literal_files() {
        let mut argv = args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--graphics", "dx12", "--"]);
        argv.extend(args(&["project with spaces.fcproj", "--graphics", "--profile-root"]));
        let launch = parse_startup(BuildFlavor::NightlyV1, argv).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(PathBuf::from(absolute())));
        assert_eq!(launch.passthrough_args, args(&["--graphics", "dx12", "--", "project with spaces.fcproj", "--graphics", "--profile-root"]));
    }

    #[test]
    fn stable_arguments_are_unchanged_and_nightly_flags_are_refused() {
        for argv in [args(&[]), args(&["--demo", "a.fcproj"]), args(&["--", "--launch-profile", "file.fcproj"])] {
            let launch = parse_startup(BuildFlavor::Stable, argv.clone()).unwrap();
            // field by field: the framework's Launch has private fields beside these
            assert!(!launch.has_launcher_separator());
            assert_eq!((launch.profile, launch.passthrough_args, launch.leading_flags), (Profile::Stable, argv, Vec::new()));
        }
        assert!(matches!(parse_startup(BuildFlavor::Stable, nightly()), Err(ProfileError::NightlyFlagsInStableBuild)));
    }

    #[test]
    fn exact_version_and_root_are_parsed_without_reinterpreting_file_names() {
        let mut argv = nightly();
        argv.extend(args(&["--profile-root", "project with spaces.fcproj"]));
        let launch = parse_startup(BuildFlavor::NightlyV1, argv).unwrap();
        assert_eq!(launch.profile, Profile::NightlyV1(PathBuf::from(absolute())));
        assert_eq!(launch.passthrough_args, args(&["--profile-root", "project with spaces.fcproj"]));
    }

    #[test]
    fn missing_duplicate_unknown_and_misplaced_profile_arguments_are_refused() {
        for argv in [
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT]),
            args(&["--profile-root", absolute()]),
            args(&["--launch-profile", "future-v2", "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--profile-root", absolute(), "--"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", "", "--"]),
            args(&["a.fcproj", "--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute()]),
        ] {
            assert!(parse_startup(BuildFlavor::NightlyV1, argv.clone()).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn recognizes_plain_and_launcher_version_queries_without_reinterpreting_files() {
        for argv in [
            args(&["--version"]),
            args(&["-V"]),
            args(&["--launch-profile", NIGHTLY_V1_CONTRACT, "--profile-root", absolute(), "--version"]),
            args(&["--profile-root", absolute(), "--launch-profile", NIGHTLY_V1_CONTRACT, "-V"]),
        ] {
            let launch = parse_startup(BuildFlavor::NightlyV1, argv.clone()).unwrap();
            assert!(launch.is_version_query(), "{argv:?}");
        }
        for name in ["--version", "-V"] {
            let literal = launch_arguments(Path::new(absolute()), &args(&[name]));
            let launch = parse_startup(BuildFlavor::NightlyV1, literal).unwrap();
            assert!(!launch.is_version_query());
            assert_eq!(launch.passthrough_args_with_launcher_separator(), args(&["--", name]));
        }
        let file_named_version = parse_startup(BuildFlavor::NightlyV1, args(&["--", "--version"])).unwrap();
        assert!(!file_named_version.is_version_query());
        assert_eq!(file_named_version.passthrough_args, args(&["--", "--version"]));
    }

    #[test]
    fn current_defaults_to_stable_and_launch_arguments_round_trip() {
        assert!(!current().is_nightly());
        assert!(current().root().is_none());
        let encoded = launch_arguments(Path::new(absolute()), &args(&["cut.fcproj"]));
        let parsed = parse_startup(BuildFlavor::NightlyV1, encoded).unwrap();
        assert_eq!(parsed.profile, Profile::NightlyV1(PathBuf::from(absolute())));
        assert_eq!(parsed.passthrough_args, args(&["cut.fcproj"]));
    }
}
