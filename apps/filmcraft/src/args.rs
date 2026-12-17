//! The desktop app's command line (`filmcraft --help`).

use craft::automation::args::{ControlOptions, EnvNames, OptionsError, Source};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// `filmcraft --help`.
pub const USAGE: &str = "\
Usage: filmcraft [options] [project.fcproj | media files...]

Options:
  --control <port>   start the localhost JSON-lines control server
                     (also: FILMCRAFT_CONTROL_PORT; requires FILMCRAFT_CONTROL_TOKEN,
                     64 random hex characters; see docs/control-protocol.md)
  --control-input-only  accept widget input only from the control server
                     (requires --control or FILMCRAFT_CONTROL_PORT)
  --experimental-project-folders  allow opening a project.fcmod manifest
  --demo             open the demo project
  --empty            start with an empty project
  --recover          recover the newest unsaved changes without asking
  --no-recover       start without asking about unsaved changes
  --data-dir <dir>   folder for auto-save, crash recovery and logs
                     (also: FILMCRAFT_DATA_DIR)
  --graphics <mode>  start with this graphics mode and keep it: default,
                     dx12 (Windows), opengl (64-bit Windows),
                     low-power (Linux), software (Windows, Linux);
                     `--graphics default` undoes an automatic fallback
  --version          print the version and exit
  -h, --help         print this help and exit
";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
pub enum Cli {
    Run(Launch),
    Help,
    Version,
}

/// Options of a normal start.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub control: ControlOptions,
    pub control_input_only: bool,
    /// A project and / or media files to open.
    pub files: Vec<String>,
    pub demo: bool,
    pub project_folders: bool,
    /// `--demo` / `--empty` given: skip Settings ▸ General ▸ At Startup.
    pub startup_flag: bool,
    pub recover: Option<bool>,
    pub data_dir: Option<std::path::PathBuf>,
    /// `--graphics <mode>`: start with this graphics mode and keep it (see `graphics.rs`).
    pub graphics: Option<craft::gpu::startup::Mode>,
    #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
    pub linked_composition: Option<PathBuf>,
}

/// Parse the arguments after the program name.
///
/// An option we don't know, or one without a usable value, is an error: opening a window for a
/// mistyped flag helps nobody, and starting without the control server that was asked for leaves
/// a script waiting for it. That holds for the whole line, so `--version --bogus` is an error
/// too, and for a port from the environment exactly as for one from `--control`.
///
/// The arguments come from `std::env::args_os`: not every argument is Unicode (a Linux file name
/// in Latin-1), and `std::env::args` panics on one. A file name that is not is passed on lossily
/// (its import then reports it missing); `--data-dir` keeps the folder exactly.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Cli, String> {
    let mut l = Launch {
        control: ControlOptions::default(),
        control_input_only: false,
        files: Vec::new(),
        demo: false,
        project_folders: false,
        startup_flag: false,
        recover: None,
        data_dir: None,
        graphics: None,
        #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
        linked_composition: None,
    };
    let (mut help, mut version) = (false, false);
    let mut args = args.into_iter();
    while let Some(raw) = args.next() {
        let a = raw.to_string_lossy();
        match a.as_ref() {
            "-h" | "--help" => help = true,
            "--version" => version = true,
            "--control" => {
                let port = args.next().ok_or("--control needs a port number")?;
                let port = port.to_string_lossy();
                l.control.port = Some(port.parse().map_err(|_| format!("--control needs a port number, got `{port}`"))?);
                l.control.sources.port = Some(Source::Flag);
            }
            "--experimental-project-folders" => l.project_folders = true,
            "--demo" => (l.demo, l.startup_flag) = (true, true),
            "--control-input-only" => l.control_input_only = true,
            "--empty" => (l.demo, l.startup_flag) = (false, true),
            "--recover" => l.recover = Some(true),
            "--no-recover" => l.recover = Some(false),
            "--data-dir" => l.data_dir = Some(args.next().map(PathBuf::from).ok_or("--data-dir needs a folder")?),
            #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
            "--linked-composition" => {
                if l.linked_composition.is_some() {
                    return Err("only one --linked-composition can be active".into());
                }
                let path = args.next().filter(|v| !v.is_empty()).ok_or("--linked-composition needs a project file")?;
                l.linked_composition = Some(PathBuf::from(path));
            }
            "--graphics" => {
                let name = args.next().ok_or_else(|| format!("--graphics needs a mode: {}", graphics_modes()))?;
                l.graphics = Some(graphics_mode(&name.to_string_lossy())?);
            }
            // everything after `--` is a file, whatever it looks like
            "--" => l.files.extend(args.by_ref().map(|f| f.to_string_lossy().into_owned())),
            // macOS adds a process serial number when it launches an app bundle
            _ if a.starts_with("-psn_") => {}
            _ if a.len() > 1 && a.starts_with('-') => return Err(format!("unknown option `{a}`")),
            _ => l.files.push(a.into_owned()),
        }
    }
    if help {
        return Ok(Cli::Help);
    }
    if version {
        return Ok(Cli::Version);
    }
    Ok(Cli::Run(l))
}

/// Resolve control settings from the environment and validate isolated input.
pub fn resolve_control(launch: &mut Launch) -> Result<(), String> {
    let names = EnvNames::for_app("FILMCRAFT");
    resolve_control_with(launch, &names.token, |flags| ControlOptions::resolve(flags, &names))
}

/// `resolve` with an inherited token variable (`token_var`) that is not Unicode taken as a token
/// that can't be used: a launch without a control port never needed it and starts as usual, and a
/// requested listener stays off with the token reason (`DisabledWhy::Token`), which an input-only
/// launch then refuses before anything else.
fn resolve_control_with(launch: &mut Launch, token_var: &str, resolve: impl Fn(ControlOptions) -> Result<ControlOptions, OptionsError>) -> Result<(), String> {
    launch.control = match resolve(launch.control.clone()) {
        Err(OptionsError::NotUnicode { shown }) if shown == token_var => {
            let mut flags = launch.control.clone();
            flags.token = Some(String::new());
            flags.sources.token = Some(Source::Env);
            let mut resolved = resolve(flags).map_err(|e| e.to_string())?;
            if resolved.port.is_none() {
                (resolved.token, resolved.sources.token) = (None, None);
            }
            resolved
        }
        other => other.map_err(|e| e.to_string())?,
    };
    if launch.control_input_only && launch.control.port.is_none() {
        return Err("--control-input-only requires --control or FILMCRAFT_CONTROL_PORT".into());
    }
    Ok(())
}

/// Whether a launch file is a FilmCraft project. The extension's case does not matter: Windows file
/// associations and the Linux MIME glob start the app for `CUT.FCPROJ` too (#850).
pub fn is_project(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("fcproj") || e.eq_ignore_ascii_case("fcmod"))
}

/// An experimental project must not prevent a normal launch from reopening a standard one.
pub fn recent_project(paths: &[String], project_folders: bool) -> Option<String> {
    paths
        .iter()
        .find(|p| {
            let path = Path::new(p);
            (project_folders || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("fcmod"))) && path.exists()
        })
        .cloned()
}

/// `path` made absolute against the working directory, so a project or media file named relative
/// to a terminal's folder is still found once the app runs from another one (Recent Projects, the
/// media paths saved in the project). Unlike `canonicalize`, `std::path::absolute` keeps symlinks
/// and adds no Windows verbatim `\\?\` prefix. A path it cannot resolve is kept as given.
pub fn absolute(path: &str) -> String {
    std::path::absolute(path).ok().and_then(|p| p.into_os_string().into_string().ok()).unwrap_or_else(|| path.to_string())
}

/// The launch files as the project to open (the first one, see [`is_project`]) and the media files
/// to import (every file that is not a project), all made [`absolute`].
pub fn project_and_media(files: &[String]) -> (Option<String>, Vec<String>) {
    let project = files.iter().find(|f| is_project(f)).map(|f| absolute(f));
    let media = files.iter().filter(|f| !is_project(f)).map(|f| absolute(f)).collect();
    (project, media)
}

fn graphics_modes() -> String {
    craft::gpu::startup::LADDER.iter().map(|m| m.name()).collect::<Vec<_>>().join(", ")
}

/// A `--graphics` value: one of this platform's modes.
fn graphics_mode(name: &str) -> Result<craft::gpu::startup::Mode, String> {
    use craft::gpu::startup::{LADDER, Mode};
    let mode = Mode::parse(name).ok_or_else(|| format!("--graphics needs one of {}, got `{name}`", graphics_modes()))?;
    if !LADDER.contains(&mode) {
        return Err(format!("--graphics {name} is not available on this platform (use one of {})", graphics_modes()));
    }
    Ok(mode)
}

/// What the app opens at launch ([`startup`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    /// A project named on the command line, or the most recent one.
    Open(String),
    /// The demo project (`--demo`).
    Demo,
    /// A new, empty project in the editor (`--empty`, Start with an Empty Project, or media files
    /// to import with no project).
    Empty,
    /// The Home page with no project open.
    Home,
}

/// The launch choice: a project on the command line first, then `--demo` / `--empty`, then
/// Settings ▸ General ▸ At Startup. Show Home, and Open Most Recent with nothing to reopen
/// (`recent`), show the Home page with no project open. Media files given on their own go into a
/// new project in the editor whatever At Startup says: a clip opened from the file manager does
/// not land in the last project. The demo opens only when asked for.
pub fn startup(project: Option<&str>, media: bool, demo: bool, startup_flag: bool, at_startup: &str, recent: Option<&str>) -> Startup {
    if let Some(p) = project {
        return Startup::Open(p.to_string());
    }
    if startup_flag {
        return if demo { Startup::Demo } else { Startup::Empty };
    }
    if media {
        return Startup::Empty;
    }
    match (at_startup, recent) {
        ("openMostRecent", Some(p)) => Startup::Open(p.to_string()),
        ("emptyProject", _) => Startup::Empty,
        _ => Startup::Home,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Cli, String> {
        parse(args.iter().map(OsString::from))
    }

    fn launch(args: &[&str]) -> Launch {
        match parse_args(args) {
            Ok(Cli::Run(l)) => l,
            other => panic!("{args:?} should start the app, got {other:?}"),
        }
    }

    #[test]
    fn project_manifest_is_never_imported_as_media() {
        let args = launch(&["--experimental-project-folders", "cut/project.fcmod", "clip.mov"]);
        assert!(args.project_folders);
        assert_eq!(project_and_media(&args.files), (Some(absolute("cut/project.fcmod")), vec![absolute("clip.mov")]));
        assert!(!launch(&["cut/project.fcmod"]).project_folders);
    }

    #[test]
    fn recent_manifest_does_not_block_a_normal_launch() {
        let root = std::env::temp_dir().join(format!("filmcraft-recent-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let manifest = root.join("project.FCMOD");
        let standard = root.join("cut.fcproj");
        std::fs::write(&manifest, []).unwrap();
        std::fs::write(&standard, []).unwrap();
        let paths = [manifest.to_string_lossy().into_owned(), standard.to_string_lossy().into_owned()];
        assert_eq!(recent_project(&paths, false), Some(paths[1].clone()));
        assert_eq!(recent_project(&paths, true), Some(paths[0].clone()));
        assert_eq!(recent_project(&paths[..1], false), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_graphics_value_lists_the_modes_this_build_accepts() {
        let error = parse_args(&["--graphics"]).unwrap_err();
        for mode in craft::gpu::startup::LADDER {
            assert!(error.contains(mode.name()), "{error}");
            assert_eq!(launch(&["--graphics", mode.name()]).graphics, Some(*mode));
        }
    }

    /// #5526: the demo opens only when asked for; Open Most Recent with nothing to reopen is Home.
    #[test]
    fn the_demo_opens_only_when_asked_for() {
        let startup = |project, demo, startup_flag, at_startup, recent| startup(project, false, demo, startup_flag, at_startup, recent);
        assert_eq!(startup(None, true, false, "showHome", None), Startup::Home, "Show Home is the Home screen, not the demo");
        assert_eq!(startup(None, true, false, "openMostRecent", None), Startup::Home, "nothing to reopen");
        assert_eq!(startup(None, true, false, "openMostRecent", Some("a.fcproj")), Startup::Open("a.fcproj".into()));
        assert_eq!(startup(None, true, false, "emptyProject", Some("a.fcproj")), Startup::Empty);
        assert_eq!(startup(None, true, true, "showHome", None), Startup::Demo, "--demo");
        assert_eq!(startup(None, false, true, "openMostRecent", Some("a.fcproj")), Startup::Empty, "--empty");
        assert_eq!(startup(Some("b.fcproj"), true, false, "showHome", None), Startup::Open("b.fcproj".into()));
    }

    /// Media files given with no project go into a new project in the editor, not behind Home.
    #[test]
    fn media_files_alone_open_in_the_editor() {
        for at_startup in ["showHome", "openMostRecent"] {
            assert_eq!(startup(None, true, false, false, at_startup, None), Startup::Empty, "{at_startup}");
        }
        // Open Most Recent with a project still there doesn't take the media into it.
        assert_eq!(startup(None, true, false, false, "openMostRecent", Some("a.fcproj")), Startup::Empty);
    }

    /// `filmcraft --help` used to open the app with "--help" as a media file to import.
    #[test]
    fn help_and_version_do_not_start_the_app() {
        assert_eq!(parse_args(&["--help"]), Ok(Cli::Help));
        assert_eq!(parse_args(&["-h"]), Ok(Cli::Help));
        assert_eq!(parse_args(&["--empty", "--help"]), Ok(Cli::Help));
        assert_eq!(parse_args(&["--version"]), Ok(Cli::Version));
        assert_eq!(parse_args(&["--version", "--help"]), Ok(Cli::Help));
        assert_eq!(parse_args(&["a.mp4", "--version"]), Ok(Cli::Version));
        for flag in ["--control", "--demo", "--empty", "--recover", "--no-recover", "--data-dir", "--version", "--help"] {
            assert!(USAGE.contains(flag), "usage lists {flag}");
        }
    }

    #[test]
    fn unknown_options_are_errors() {
        assert_eq!(parse_args(&["--frobnicate"]), Err("unknown option `--frobnicate`".to_string()));
        assert!(parse_args(&["a.mp4", "-x"]).is_err());
        assert!(parse_args(&["--Help"]).is_err());
        assert!(parse_args(&["--control"]).is_err(), "missing port");
        assert!(parse_args(&["--control", "abc"]).unwrap_err().contains("abc"));
        assert!(parse_args(&["--control", "70000"]).is_err(), "not a port");
        assert!(parse_args(&["--data-dir"]).is_err(), "missing folder");
        // the whole line is checked, whatever comes first
        assert_eq!(parse_args(&["--version", "--bogus"]), Err("unknown option `--bogus`".to_string()));
        assert_eq!(parse_args(&["--bogus", "--version"]), Err("unknown option `--bogus`".to_string()));
        assert_eq!(parse_args(&["--help", "--bogus"]), Err("unknown option `--bogus`".to_string()));
        assert!(parse_args(&["--help", "--control"]).is_err());
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
    #[test]
    fn linked_composition_is_separate_from_media_and_respects_the_delimiter() {
        let start = launch(&["--linked-composition", "title.ecproj", "cut.fcproj", "--", "--linked-composition"]);
        assert_eq!(start.linked_composition.as_deref(), Some(Path::new("title.ecproj")));
        assert_eq!(start.files, ["cut.fcproj", "--linked-composition"]);
        assert!(parse_args(&["--linked-composition", "one", "--linked-composition", "two"]).is_err());
        assert!(parse_args(&["--linked-composition"]).is_err());
    }

    #[test]
    fn known_options_and_files_parse_as_before() {
        let none = launch(&[]);
        assert_eq!(
            none,
            Launch {
                control: ControlOptions::default(),
                control_input_only: false,
                files: vec![],
                demo: false,
                project_folders: false,
                startup_flag: false,
                recover: None,
                data_dir: None,
                graphics: None,
                #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
                linked_composition: None,
            }
        );
        let l = launch(&["--control", "9886", "--empty", "--no-recover", "--data-dir", "/tmp/fc", "cut.fcproj", "a.mp4"]);
        assert_eq!(l.control.port, Some(9886));
        assert_eq!((l.demo, l.startup_flag, l.recover), (false, true, Some(false)));
        assert_eq!(l.data_dir, Some(std::path::PathBuf::from("/tmp/fc")));
        assert_eq!(l.files, ["cut.fcproj", "a.mp4"]);
        assert_eq!((launch(&["--demo"]).demo, launch(&["--demo"]).startup_flag, launch(&["--recover"]).recover), (true, true, Some(true)));
        // `--` ends the options; a lone `-` and macOS' process serial number are not options
        assert_eq!(launch(&["--", "--odd name.mov", "-h"]).files, ["--odd name.mov", "-h"]);
        assert_eq!(launch(&["-", "-psn_0_12345"]).files, ["-"]);
    }

    /// `std::env::args` panics on an argument that is not Unicode, so such a file name (Latin-1 on
    /// Linux) stopped the app before its window opened.
    #[cfg(unix)]
    #[test]
    fn arguments_that_are_not_unicode_still_start_the_app() {
        use std::os::unix::ffi::OsStringExt;
        let dir = OsString::from_vec(b"/tmp/d\xe9".to_vec());
        let file = OsString::from_vec(b"caf\xe9.mov".to_vec());
        let Ok(Cli::Run(l)) = parse([OsString::from("--data-dir"), dir.clone(), file.clone(), OsString::from("--"), file]) else {
            panic!("should start the app");
        };
        assert_eq!(l.data_dir, Some(PathBuf::from(dir)), "the data folder is kept exactly");
        assert_eq!(l.files, ["caf\u{fffd}.mov", "caf\u{fffd}.mov"]);
    }

    /// Windows file associations and the Linux MIME glob match `CUT.FCPROJ` too; it used to be
    /// imported as a media file instead of opened (#850).
    #[test]
    fn a_project_is_recognised_whatever_the_case_of_its_extension() {
        for p in ["cut.fcproj", "CUT.FCPROJ", "Cut.FcProj", "/edits/a b.fcproj", r"C:\Edits\CUT.FCPROJ"] {
            assert!(is_project(p), "{p}");
        }
        for p in ["cut.mp4", "fcproj", ".fcproj", "a.fcproj.mov", "a.fcprojx", ""] {
            assert!(!is_project(p), "{p}");
        }
    }

    /// Relative launch paths were opened and imported as given, so the project's media paths and
    /// Recent Projects pointed nowhere once the app ran from another folder (#850).
    #[test]
    fn launch_files_are_made_absolute_and_split_case_insensitively() {
        let cwd = std::env::current_dir().unwrap();
        let nested = Path::new("clips").join("a.mp4");
        let already = cwd.join("b.wav").to_string_lossy().into_owned();
        let files = ["Cut.FCPROJ".to_string(), nested.to_string_lossy().into_owned(), "other.fcproj".to_string(), already.clone()];
        let (project, media) = project_and_media(&files);
        assert_eq!(project, Some(cwd.join("Cut.FCPROJ").to_string_lossy().into_owned()));
        assert_eq!(media, [cwd.join(&nested).to_string_lossy().into_owned(), already]);
        for p in media.iter().chain(&project) {
            assert!(Path::new(p).is_absolute() && !p.starts_with(r"\\?\"), "{p}");
        }
        assert_eq!(project_and_media(&[]), (None, vec![]));
        // nothing to resolve against: kept as given rather than dropped
        assert_eq!(absolute(""), "");
    }

    #[test]
    fn isolated_input_is_explicit_and_requires_a_control_server() {
        assert!(!launch(&["--control", "9886"]).control_input_only);
        let mut missing = launch(&["--control-input-only"]);
        assert!(resolve_control_with(&mut missing, TOKEN, Ok).is_err());
        let mut given = launch(&["--control-input-only", "--control", "9886"]);
        assert!(resolve_control_with(&mut given, TOKEN, Ok).is_ok());
        let mut isolated = launch(&["--control-input-only"]);
        let source = ControlOptions { port: Some(9886), ..ControlOptions::default() };
        assert!(resolve_control_with(&mut isolated, TOKEN, |flags| Ok(ControlOptions::merged(flags, source.clone()))).is_ok());
        assert_eq!(parse_args(&["--control-input-only", "--help"]), Ok(Cli::Help));
        assert!(USAGE.contains("--control-input-only"));
    }

    const TOKEN: &str = "FILMCRAFT_CONTROL_TOKEN";

    /// The environment as `ControlOptions::resolve` reads it with a token variable that is not
    /// Unicode: an error while the token is looked up there (no token flag), the flags otherwise.
    fn non_unicode_token(flags: ControlOptions) -> Result<ControlOptions, OptionsError> {
        if flags.token.is_none() { Err(OptionsError::NotUnicode { shown: TOKEN.into() }) } else { Ok(flags) }
    }

    /// An inherited token variable that is not Unicode stops no launch: without a port it is never
    /// needed, and with one the listener has no usable token and stays off with that reason.
    #[test]
    fn a_token_variable_that_is_not_unicode_disables_only_the_listener() {
        let mut plain = launch(&[]);
        assert!(resolve_control_with(&mut plain, TOKEN, non_unicode_token).is_ok());
        assert_eq!((plain.control.port, plain.control.token), (None, None));
        let mut served = launch(&["--control", "9886"]);
        assert!(resolve_control_with(&mut served, TOKEN, non_unicode_token).is_ok());
        assert_eq!(served.control.port, Some(9886));
        assert!(served.control.given_server_token().is_err(), "no usable token: the server is disabled");
        let mut isolated = launch(&["--control-input-only", "--control", "9886"]);
        assert!(resolve_control_with(&mut isolated, TOKEN, non_unicode_token).is_ok(), "refused later, when the server can't start");
        // another variable that is not Unicode is still a usage error
        let port = |_: ControlOptions| -> Result<ControlOptions, OptionsError> { Err(OptionsError::NotUnicode { shown: "FILMCRAFT_CONTROL_PORT".into() }) };
        assert!(resolve_control_with(&mut launch(&[]), TOKEN, port).is_err());
    }
}
