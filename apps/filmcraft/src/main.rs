//! FilmCraft desktop app.
//!
//! Usage: `filmcraft [--control <port>] [--demo|--empty] [--recover|--no-recover] [--data-dir <dir>]
//! [project.fcproj | media files…]`; `--help` prints the options, `--version` the version. An
//! unknown option is an error (exit code 2), not a file to open.
//!
//! Without a project, media, `--demo` or `--empty`, Settings ▸ General ▸ At Startup decides: Show Home
//! (the Home page with no project open: New Project, Demo project and the recent projects),
//! Open Most Recent (Home when none is there), or an empty project. `--demo` opens the demo project.
//!
//! On macOS, files opened from Finder, with Open With or on the Dock icon arrive as Apple events and
//! open like the files on the command line.
//!
//! `--control <port>` (or `FILMCRAFT_CONTROL_PORT`) starts a localhost JSON-lines control server;
//! `FILMCRAFT_CONTROL_TOKEN` is required (see `docs/control-protocol.md`).
//! see `filmcraft_ui_egui::control` for the methods. A port that is not a number is an error from
//! either source.
//!
//! Auto-save and the crash-recovery journal run in every session (data in `--data-dir`, else
//! `FILMCRAFT_DATA_DIR`, else the per-user application data folder). If a previous session died
//! with unsaved changes the app asks to recover them; `--recover` recovers the newest without
//! asking, `--no-recover` starts without asking (the changes stay available via File ▸ Recover
//! Unsaved Changes…).
//!
//! `log` records go to standard error and `<data dir>/Logs/filmcraft.log` (`RUST_LOG` sets the
//! levels).
#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod app_nap;
mod args;
mod audio;
mod audio_in;
#[cfg(test)]
mod build_channel;
mod build_flavor;
mod control_server;
#[cfg(target_os = "linux")]
mod dev_icon;
mod graphics;
mod launch_profile;
mod nightly_session;
mod process_identity;
mod profile_root;

use args::{Cli, Launch};
use chrono::TimeZone;
use craft::gpu::startup::{self, Mode, Start, probe};
use craft::platform::open::{FileIntake, Intake};
use filmcraft_engine::Session;
use filmcraft_engine::autosave::{AutosaveConfig, default_data_dir};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::window_state::{DisplayBounds, FILE_NAME as WINDOW_STATE_FILE, WindowState};
use serde_json::json;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Whether the app runs from an app bundle (`exe` in `<name>.app/Contents/MacOS/`). The bundle then
/// supplies the Dock icon: its `CFBundleIconFile`, or the custom icon the user pasted in Finder's
/// Get Info. Setting an icon at runtime would replace the user's icon for as long as the app runs
/// (#4790), so the window gets an empty icon, which eframe takes as "leave the icon alone". Without
/// an executable path, the app sets its own icon.
fn leaves_icon_to_bundle(exe: Option<&std::path::Path>) -> bool {
    exe.is_some_and(in_app_bundle)
}

/// Whether `exe` is the executable of a macOS app bundle: `<name>.app/Contents/MacOS/<exe>`.
fn in_app_bundle(exe: &std::path::Path) -> bool {
    let named = |dir: Option<&std::path::Path>, name: &str| dir.and_then(std::path::Path::file_name).is_some_and(|n| n.eq_ignore_ascii_case(name));
    let macos = exe.parent();
    let contents = macos.and_then(std::path::Path::parent);
    let bundle = contents.and_then(std::path::Path::parent);
    named(macos, "MacOS") && named(contents, "Contents") && bundle.and_then(std::path::Path::extension).is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// Print `text` (stdout, or stderr for an error). A Windows release build has no console
/// (`windows_subsystem = "windows"`), so there it is also shown in a message box: otherwise `--help`
/// would print nothing and a bad option would quit without a word.
fn tell(text: &str, error: bool) {
    if error {
        eprint!("{text}");
    } else {
        print!("{text}");
    }
    #[cfg(all(target_os = "windows", not(debug_assertions)))]
    {
        let level = if error { rfd::MessageLevel::Error } else { rfd::MessageLevel::Info };
        let _ = rfd::MessageDialog::new().set_level(level).set_title(filmcraft_ui_egui::os_window::name()).set_description(text).show();
    }
}

/// The exact version this build reports: the prepared nightly identity, or the workspace version.
fn version_text() -> &'static str {
    env!("FILMCRAFT_BUILT_VERSION")
}

/// The commit the nightly identity was prepared from, when the build was given one.
fn built_commit() -> Option<&'static str> {
    option_env!("FILMCRAFT_BUILT_COMMIT")
}

fn initialize_nightly_process_identity() -> Result<(), process_identity::IdentityError> {
    let app_id = filmcraft_ui_egui::os_window::id_for(filmcraft_ui_egui::os_window::LaunchIdentity::NightlyV1);
    process_identity::initialize(build_flavor::COMPILED == build_flavor::BuildFlavor::NightlyV1, app_id)
}

/// Whether a refusal may also open a native message box. Standard error always carries the reason;
/// this only adds a box where one renders without the app's event loop. Never on macOS: rfd's alert
/// there needs the AppKit run loop this start has not reached, so a refused nightly launch hung in
/// an invisible modal instead of exiting (GridCraft Mac smoke, 2026-11-26).
fn refusal_dialog(flavor: build_flavor::BuildFlavor, desktop_session: bool, macos: bool) -> bool {
    build_flavor::needs_native_error(flavor, desktop_session) && !macos
}

/// Say why a nightly launch profile was refused: in the log, and on a Windows or X11/Wayland desktop
/// also in a native dialog (a Dock or Start Menu start has no console to read). macOS keeps the log
/// and standard error: a modal before its event loop never appears.
fn report_launch_profile_error(error: &str) {
    eprintln!("{} launch profile: {error}", filmcraft_ui_egui::os_window::name());
    let desktop_session = cfg!(windows)
        || cfg!(target_os = "macos")
        || (cfg!(target_os = "linux") && ["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty())));
    if refusal_dialog(build_flavor::COMPILED, desktop_session, cfg!(target_os = "macos")) {
        if let Err(error) = initialize_nightly_process_identity() {
            eprintln!("filmcraft launch profile: {error}");
            return;
        }
        let _ = rfd::MessageDialog::new()
            .set_title(filmcraft_ui_egui::os_window::name())
            .set_description(error)
            .set_level(rfd::MessageLevel::Error)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

/// Select the immutable launch profile before any startup service or side effect, and give the
/// data directory (and every path derived from it) the profile's root.
///
/// Returns the arguments the rest of the start parses, or `None` when this was a version query.
fn prepare_launch() -> Option<Vec<std::ffi::OsString>> {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // Bare version queries do not resolve a profile or depend on HOME/LOCALAPPDATA.
    if build_flavor::COMPILED == build_flavor::BuildFlavor::NightlyV1 && matches!(argv.as_slice(), [arg] if arg == "--version" || arg == "-V") {
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), "FilmCraft {}", build_flavor::version(build_flavor::COMPILED, version_text()));
        return None;
    }
    // The graphics test child is an internal re-entry of this same program
    // (`--test-graphics-start <mode>` [profile tokens]): its mode and root come from the parent,
    // never from the environment.
    let internal = argv.first().is_some_and(|arg| arg == probe::CHILD_ARG);
    let startup_args = if internal { argv.get(2..).unwrap_or_default().to_vec() } else { argv.clone() };
    let early = launch_profile::prepare_launch(build_flavor::COMPILED, startup_args).unwrap_or_else(|error| {
        report_launch_profile_error(&error.to_string());
        std::process::exit(2)
    });
    // Plain `--version`/`-V`, or the Launcher's `--launch-profile nightly-v1 --profile-root <dir>
    // --version`: answered before process identity, logging or any window.
    if build_flavor::COMPILED == build_flavor::BuildFlavor::NightlyV1 && !internal && early.is_version_query() {
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), "FilmCraft {}", build_flavor::version(build_flavor::COMPILED, version_text()));
        return None;
    }
    if let Err(error) = initialize_nightly_process_identity() {
        report_launch_profile_error(&error.to_string());
        std::process::exit(2);
    }
    let identity =
        if early.profile.is_nightly() { filmcraft_ui_egui::os_window::LaunchIdentity::NightlyV1 } else { filmcraft_ui_egui::os_window::LaunchIdentity::Stable };
    if let Err(error) = filmcraft_ui_egui::os_window::select_identity(identity) {
        report_launch_profile_error(&error);
        std::process::exit(2);
    }
    // Every data root below comes from `default_data_dir`, which the override now answers first:
    // preferences, workspaces, presets, auto-save, recovery, logs, crash logs, caches and models.
    if let Some(root) = launch_profile::current().root()
        && let Err(error) = filmcraft_engine::autosave::set_data_dir_override(root.to_path_buf())
    {
        report_launch_profile_error(&error);
        std::process::exit(2);
    }
    let _ = filmcraft_ui_egui::os_window::set_display_version(match build_flavor::COMPILED {
        build_flavor::BuildFlavor::Stable => version_text().to_owned(),
        build_flavor::BuildFlavor::NightlyV1 => build_flavor::version(build_flavor::COMPILED, version_text()),
    });
    Some(runnable_argv(internal, argv, &early))
}

/// What `main` parses once the profile is selected. A Launcher start gets the profile's own
/// passthrough arguments behind the launcher's `--`, so they stay files: the raw argv still
/// holds `--launch-profile`/`--profile-root`, which `args::parse` refuses as unknown options,
/// so every Nightly GUI start would exit 2. A start through one of this repository's Linux
/// wrappers gets them without it, so `--graphics`, `--demo` and the like stay options; the
/// plain Linux tar's doubled `--` keeps just the caller's one. The graphics test child keeps its `--test-graphics-start <mode>` re-entry
/// line, and ignores the tokens after it ([`probe::child_main`]).
fn runnable_argv(internal: bool, argv: Vec<std::ffi::OsString>, launch: &launch_profile::Launch) -> Vec<std::ffi::OsString> {
    if internal {
        return argv;
    }
    // The repository's own Linux wrappers (the plain tar's, and the deb, rpm, AppImage, Arch,
    // Flatpak and distro tar launchers') put the user's arguments behind their `--`, so those
    // stay options and files as typed: the tail is the passthrough list without the separator.
    // The plain tar adds its separator even when the caller supplied one; the caller's own then
    // stays, and the packaged launchers drop it before forwarding. Only another launcher, such
    // as ArtCraft Launcher with its private root, keeps its `--`: all it passes are files.
    let wrapper_start = cfg!(target_os = "linux") && launch.has_launcher_separator() && launch.profile.root().is_some_and(is_wrapper_profile_root);
    let tail = if wrapper_start { launch.passthrough_args.clone() } else { launch.passthrough_args_with_launcher_separator() };
    launch.leading_flags.iter().cloned().chain(tail).collect()
}

/// The profile root a repository-owned Linux wrapper starts with: the plain tar's shared default
/// root, or the packaged launchers' `<data>/filmcraft-nightly/profile`.
fn is_wrapper_profile_root(root: &std::path::Path) -> bool {
    root.ends_with("filmcraft-nightly/profile") || craft::nightly::canonical_profile_root(profile_root::APP_ID).is_ok_and(|canonical| canonical == root)
}

fn nightly_cli_override_error(nightly: bool, launch: &Launch) -> Option<&'static str> {
    if !nightly {
        return None;
    }
    if launch.control.port.is_some() || launch.control_input_only {
        return Some("filmcraft: a nightly-v1 start does not start the stable control server; drive FilmCraft Nightly through ArtCraft Launcher");
    }
    if launch.data_dir.is_some() {
        return Some("filmcraft: nightly-v1 cannot be combined with --data-dir; use --launch-profile nightly-v1 --profile-root <dir>");
    }
    None
}

fn reject_nightly_cli_overrides(nightly: bool, launch: &Launch) {
    if let Some(error) = nightly_cli_override_error(nightly, launch) {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

fn main() -> eframe::Result {
    let Some(arguments) = prepare_launch() else { return Ok(()) };
    let nightly = launch_profile::current().is_nightly();
    // Windows: the update helper is a copy of this program started with `--finish-update`. A
    // Nightly is updated by ArtCraft Launcher, never by the stable updater.
    #[cfg(windows)]
    if !nightly && let Some(result) = craft::update::self_update::finish(&filmcraft_ui_egui::UPDATE_APP, &arguments) {
        std::process::exit(i32::from(result.is_err()));
    }
    // Windows: the graphics test start is this program started with
    // `--test-graphics-start <mode>`. It creates the device the window would, then exits.
    let args: Vec<std::ffi::OsString> = arguments.clone();
    let test_setup = |mode| {
        let mut options = native_options(false, None, None);
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
            apply_graphics(setup, mode);
        }
        options.wgpu_options.wgpu_setup
    };
    if let Some(code) = probe::child_main(&args, test_setup) {
        std::process::exit(code);
    }
    // First, so the panic hook and every start-up record are logged.
    let logger = craft::platform::logs::install(craft::platform::logs::LogNames::new("filmcraft"));
    // A Nightly start inherits no stable control server: the Launcher protocol has no per-launch
    // options, and a nightly must never share stable's socket or port.
    let mut launch = match args::parse(arguments.clone()) {
        Ok(Cli::Run(l)) => l,
        Ok(Cli::Help) => {
            tell(args::USAGE, false);
            return Ok(());
        }
        Ok(Cli::Version) => {
            tell(&format!("filmcraft {}\n", version_text()), false);
            return Ok(());
        }
        Err(e) => {
            tell(&format!("filmcraft: {e}\n\n{}", args::USAGE), true);
            std::process::exit(2);
        }
    };
    reject_nightly_cli_overrides(nightly, &launch);
    if !nightly && let Err(e) = args::resolve_control(&mut launch) {
        tell(&format!("filmcraft: {e}\n\n{}", args::USAGE), true);
        std::process::exit(2);
    }
    let data_root = launch.data_dir.clone().or_else(default_data_dir);
    // Agent windows use the requested default geometry and never disturb the interactive user's
    // saved rectangle. The normal app restores one authoritative FilmCraft-owned state file.
    let window_state_path = if launch.control.port.is_none() { data_root.as_ref().map(|dir| dir.join(WINDOW_STATE_FILE)) } else { None };
    let restored_window = window_state_path.as_deref().and_then(WindowState::load);
    let attached_displays = restored_window.and_then(|_| attached_display_bounds());
    #[cfg(target_os = "windows")]
    let restored_window_position = restored_window.and_then(|state| state.physical_position(attached_displays.as_deref()));
    #[cfg(not(target_os = "windows"))]
    let restored_window_position: Option<[i32; 2]> = None;
    let log_dir = data_root.as_ref().map(|d| d.join("Logs"));
    log::info!("{} {} ({} {})", filmcraft_ui_egui::os_window::name(), version_text(), std::env::consts::OS, std::env::consts::ARCH);
    // The log file lives next to the crash logs; opened after the arguments, so `--help`,
    // `--version` and usage errors leave no file behind. Records logged until now go in first.
    let mut log_file = None;
    if let Some(logger) = logger {
        match log_dir.as_deref().map(|d| logger.attach_dir(d)) {
            Some(Ok(path)) => {
                log::info!("log file {}", path.display());
                log_file = Some(path);
            }
            Some(Err(e)) => log::warn!("no log file: {e}"),
            None => {
                logger.stderr_only();
                log::warn!("no log file: no data directory (set FILMCRAFT_DATA_DIR or --data-dir)");
            }
        }
    }
    app_nap::disable();
    // The dev desktop entry is stable-only state under the XDG data dir; a Nightly profile is
    // fenced away from it and the Launcher owns its own entry.
    #[cfg(target_os = "linux")]
    if !nightly {
        dev_icon::ensure_dev_desktop_entry();
    }
    // Panics anywhere go to <data dir>/Logs/crash-<day>.log with a backtrace; the UI pass and
    // frame workers catch them and keep running.
    craft::platform::logs::crash::install("filmcraft", version_text(), log_dir);
    // OS hardware video decoders (VideoToolbox on macOS) in front of our own; Settings ▸ Playback ▸
    // Hardware decoding switches them off. Unsupported streams and failures use our decoders.
    register_hardware_decoders();
    // Which graphics backends and adapter the window starts with: `--graphics`, else the saved
    // mode, which moves on after starts that died before their window painted (a driver crash),
    // see graphics.rs.
    let fonts = craft::font_catalog::app::AppFonts { dirs: data_root.as_ref().map(|d| vec![d.join("Fonts")]).unwrap_or_default(), ..Default::default() };
    filmcraft_ui_egui::framework::start_font_catalog(fonts);
    let mut graphics = Start::begin(data_root.as_deref(), launch.graphics, version_text());
    // Windows: test the mode in a child process first when anything changed since the last start
    // that worked, so a driver that hangs moves on to the next mode, or ends in a message saying
    // what each mode did, instead of a FilmCraft that runs with no window (#1061, #2634).
    // A Nightly's test child runs under the same private profile: its arguments follow the mode, and
    // `prepare_launch` reads them there.
    let child_args = launch_profile::current().root().map(|root| launch_profile::launch_arguments(root, &[])).unwrap_or_default();
    if let Err(failed) = probe::choose(&mut graphics, launch.graphics.is_some(), log_file.as_deref(), &child_args) {
        let last = failed.last().map(|(_, error)| error.as_str()).unwrap_or_default();
        let msg = graphics::failure_message(last, &failed, log_file.as_deref());
        log::error!("{msg}");
        craft::platform::logs::crash::record(&msg);
        graphics.abandon();
        let _ = rfd::MessageDialog::new().set_title("FilmCraft").set_description(&msg).set_level(rfd::MessageLevel::Error).show();
        std::process::exit(1);
    }
    // The GPU export renderer creates its own wgpu instance with every backend; after a start
    // fell back, that would load the driver that failed. Exports then composite on the CPU.
    if graphics.mode() == Mode::Default {
        register_gpu_frame_renderer();
    }
    let graphics = Arc::new(Mutex::new(graphics));
    // Nightly session health: a private record, finished only on a controlled exit, so a start
    // that never reached one (a crash, a kill, a driver hang) is reported next time. No document
    // names, paths or diagnostics are collected. Stable starts (and a failed record) own none.
    let (nightly_session, session_health_warning) =
        match nightly_session::Session::begin_with_health(launch_profile::current().root(), version_text(), built_commit()) {
            Ok(state) => state,
            Err(error) => {
                log::warn!("Nightly session health is unavailable: {error}");
                (None, true)
            }
        };
    let previous_nightly_unclean = nightly_session.as_ref().is_some_and(nightly_session::Session::previous_unclean);
    // Set once a window posted the interruption notice; until then the record must survive.
    let unclean_notice_shown = Arc::new(AtomicBool::new(false));
    let nightly_session: nightly_session::Shared = Arc::new(std::sync::Mutex::new(nightly_session));
    if launch_profile::current().is_nightly() {
        // The app's exit hook is the controlled return on macOS, where every quit ends the process
        // inside AppKit's terminate, after `on_exit` and before `run_native` returns.
        let shared = nightly_session.clone();
        let shown = unclean_notice_shown.clone();
        filmcraft_ui_egui::exit_hook::set(Box::new(move || {
            nightly_session::finish_once(&shared, shown.load(Ordering::Relaxed));
        }));
    }
    let session_notice = launch_profile::current().is_nightly().then(|| SessionNotice {
        previous_unclean: previous_nightly_unclean,
        warning: session_health_warning,
        shown: unclean_notice_shown.clone(),
    });
    // Before the event loop starts, so it hears of the files that launched the app too.
    let os_requests = OsRequests::new();
    #[cfg(target_os = "macos")]
    let _apple_events = craft::platform::open::apple_events::install(os_requests.intake.sender());
    // A panic in a FilmCraft started again for it saved the next mode for the next launch.
    let mut next_saved = false;
    let started = loop {
        let mut options = native_options(launch.control.port.is_some(), restored_window, attached_displays.as_deref());
        // Before eframe creates the wgpu instance (e.g. no OpenGL on Windows, see graphics.rs).
        let mode = lock_graphics(&graphics).mode();
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
            apply_graphics(setup, mode);
        }
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        if mode == Mode::Default {
            graphics::enable_nvdec_vulkan(&mut options);
        }
        let app_created = Arc::new(AtomicBool::new(false));
        let creator = app_creator(
            launch.clone(),
            graphics.clone(),
            Arc::clone(&app_created),
            window_state_path.clone(),
            restored_window,
            restored_window_position,
            session_notice.clone(),
            os_requests.clone(),
        );
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eframe::run_native(filmcraft_ui_egui::os_window::name(), options, creator)));
        let app_created = app_created.load(Ordering::Relaxed);
        let result = match run {
            Ok(result) => result,
            // After start-up the app's own guards had their chance: as before, the panic goes on.
            Err(panic) if app_created => std::panic::resume_unwind(panic),
            // wgpu turns its validation errors into panics: one before the app existed is a
            // failed graphics start, e.g. a GPU that claimed the window's surface and could not
            // configure it (NVIDIA 470 on Wayland, #2553). The crash log has the backtrace.
            Err(panic) => {
                let what = format!("the graphics device panicked: {}", craft::platform::logs::crash::Panicked::of(panic.as_ref()).message);
                log::warn!("graphics start failed: {what}");
                // Logged; not for the in-app error window of a start that follows.
                let _ = craft::platform::logs::crash::take_last();
                let mut graphics = lock_graphics(&graphics);
                let previous_mode = graphics.mode();
                // A relaunched process must be able to acquire the nightly profile lease, so it
                // is released just before the spawn; a process that does not relaunch keeps it.
                if let Some(code) = graphics.relaunch_once(&what, || nightly_session::release(&nightly_session)) {
                    std::process::exit(code);
                }
                next_saved = graphics.mode() != previous_mode;
                Err(eframe::Error::AppCreation(what.into()))
            }
        };
        match &result {
            // wgpu reported the failure (no adapter, device creation failed) before the app
            // existed: try the next mode in this process.
            Err(e) if !app_created && startup::is_graphics_failure(e) && lock_graphics(&graphics).step_down(&e.to_string()) => {
                log::warn!("graphics start failed: {e}");
                continue;
            }
            // Closed before the second frame: the window still came up.
            Ok(()) if app_created => lock_graphics(&graphics).confirm(),
            _ => {}
        }
        break result;
    };
    // However it ended, this start no longer counts as one that died.
    lock_graphics(&graphics).finish();
    // A controlled return (including a handled startup error): finish the record here, once.
    // On macOS a window that was created already finished it in the exit hook, so this is a no-op.
    nightly_session::finish_once(&nightly_session, unclean_notice_shown.load(Ordering::Relaxed));
    // The window could not be created (no usable GPU / graphics driver, no display): say so
    // instead of exiting silently, and keep the reason in the crash log.
    if let Err(e) = &started {
        // `--control-input-only` without a control server: the session is unreachable by design,
        // and an unattended launch cannot dismiss a dialog. Exit directly with the reason in the
        // log (#3436); every other start failure keeps the window-failure dialog below.
        if let eframe::Error::AppCreation(inner) = e
            && inner.downcast_ref::<control_server::ControlServerRequired>().is_some()
        {
            log::error!("{inner}");
            std::process::exit(1);
        }
        let graphics = lock_graphics(&graphics);
        let mut msg = graphics::failure_message(&e.to_string(), graphics.failed(), log_file.as_deref());
        // A panic saved the next mode, and this start could not go on in it: the next one will.
        if next_saved {
            msg.push_str(&format!("\n\nThe next start uses {}.", graphics::label(graphics.mode())));
        }
        log::error!("{msg}");
        craft::platform::logs::crash::record(&msg);
        let _ = rfd::MessageDialog::new().set_title("FilmCraft").set_description(&msg).set_level(rfd::MessageLevel::Error).show();
    }
    started
}

/// The message for the status bar (and the log) when a start-up step failed; the launch goes on
/// with what it has, but never silently. A step that partly worked (an import where some files
/// came in and others did not) reports the ones that failed from its `errors` list.
fn startup_error(result: filmcraft_engine::Result<serde_json::Value>) -> Option<String> {
    let message = match result {
        Err(e) => e.to_string(),
        Ok(value) => {
            let errors: Vec<&str> =
                value.get("errors").and_then(serde_json::Value::as_array).map(|a| a.iter().filter_map(serde_json::Value::as_str).collect()).unwrap_or_default();
            if errors.is_empty() {
                return None;
            }
            errors.join("; ")
        }
    };
    log::error!("{message}");
    Some(message)
}

fn lock_graphics(graphics: &Mutex<Start>) -> MutexGuard<'_, Start> {
    graphics.lock().unwrap_or_else(|error| error.into_inner())
}

/// The main window's options; built for each start attempt (they hold a one-shot hook).
/// The suite's start-up policy for `mode` ([`startup::apply`]), and the compositor's optional device
/// features wherever the adapter has them (16-bit normalized textures: 10-bit video uploads as its
/// codes instead of converted half-float planes). The test start and the window both use it, so the
/// test creates the device the window will.
fn apply_graphics(setup: &mut eframe::egui_wgpu::WgpuSetupCreateNew, mode: Mode) {
    startup::apply(setup, mode);
    let device_descriptor = setup.device_descriptor.clone();
    setup.device_descriptor = Arc::new(move |adapter| {
        let mut descriptor = device_descriptor(adapter);
        descriptor.required_features |= filmcraft_gpu::optional_features(adapter);
        descriptor
    });
}

/// A valid saved rectangle replaces the safe default before eframe creates its hidden native
/// window. Windows position is applied in physical pixels in `app_creator`, after eframe's own
/// builder application and before the first frame is shown; other platforms use the builder.
fn native_options(agent: bool, restored: Option<WindowState>, displays: Option<&[DisplayBounds]>) -> eframe::NativeOptions {
    #[cfg(target_os = "macos")]
    let (stable, nightly): (&[u8], &[u8]) =
        (include_bytes!("../../../assets/app-icon/filmcraft-macos-512.png"), include_bytes!("../../../assets/app-icon/filmcraft-nightly-macos-512.png"));
    #[cfg(not(target_os = "macos"))]
    let (stable, nightly): (&[u8], &[u8]) = (
        include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/ai.storyteller.filmcraft.png"),
        include_bytes!("../../../assets/app-icon/filmcraft-nightly.png"),
    );
    let png = if build_flavor::COMPILED == build_flavor::BuildFlavor::NightlyV1 { nightly } else { stable };
    let defaults = craft::behavior::placement::Defaults::new([1600.0, 980.0], [900.0, 560.0]);
    let mut spec = craft::ui::shell::app::AppSpec::new(filmcraft_ui_egui::os_window::app_id(), filmcraft_ui_egui::os_window::name(), defaults)
        .frame(frame_decision())
        .prefer_x11_for_drops();
    if leaves_icon_to_bundle(std::env::current_exe().ok().as_deref()) {
        // Unset, eframe would give the window its own default icon.
        spec.icon = Some(Arc::new(egui::IconData::default()));
    } else {
        spec = spec.icon(png);
    }
    if agent {
        spec = spec.automated();
    }
    let mut options = craft::ui::shell::app::native_options(&spec);
    if let Some(state) = restored {
        if filmcraft_uses_x11() {
            options.viewport = options.viewport.with_inner_size([state.width, state.height]);
            if let Some(displays) = displays {
                let displays = displays.to_vec();
                // eframe calls this after its size clamp and before creating the native window.
                options.window_builder = Some(Box::new(move |viewport| state.apply_clamped_position(viewport, &displays)));
            }
        } else {
            options.viewport = state.apply_to(options.viewport, displays);
        }
    }
    options
}

/// Enumerate attached displays before native creation so a rectangle saved on a disconnected
/// monitor does not reopen permanently off-screen. `display-info` reports logical bounds on macOS
/// and Linux, and physical bounds on Windows.
fn attached_display_bounds() -> Option<Vec<DisplayBounds>> {
    let displays = match display_info::DisplayInfo::all() {
        Ok(displays) => displays,
        Err(error) => {
            log::warn!("can't validate restored window position against attached displays: {error}");
            return None;
        }
    };
    let correct_wayland_scale = cfg!(target_os = "linux") && filmcraft_uses_x11() && display_info_uses_wayland();
    Some(
        displays
            .into_iter()
            .filter_map(|display| {
                // Keep Windows bounds in physical pixels for scale-aware initial placement.
                // Correct display-info's Wayland logical bounds when FilmCraft uses XWayland.
                let scale = display.scale_factor;
                let (x, y, width, height) =
                    normalized_display_bounds(display.x as f32, display.y as f32, display.width as f32, display.height as f32, scale, correct_wayland_scale)?;
                if !x.is_finite()
                    || !y.is_finite()
                    || !width.is_finite()
                    || !height.is_finite()
                    || !scale.is_finite()
                    || scale <= 0.0
                    || width <= 0.0
                    || height <= 0.0
                {
                    return None;
                }
                Some(DisplayBounds {
                    rect: egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width, height)),
                    scale_factor: scale,
                    primary: display.is_primary,
                })
            })
            .collect(),
    )
}

fn normalized_display_bounds(x: f32, y: f32, width: f32, height: f32, scale: f32, correct_wayland_scale: bool) -> Option<(f32, f32, f32, f32)> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let multiplier = if correct_wayland_scale { scale } else { 1.0 };
    let bounds = (x * multiplier, y * multiplier, width * multiplier, height * multiplier);
    [bounds.0, bounds.1, bounds.2, bounds.3].iter().all(|value| value.is_finite()).then_some(bounds)
}

/// Whether the shell opens the root window on X11: the same check `AppSpec::prefer_x11_for_drops` makes.
fn filmcraft_uses_x11() -> bool {
    craft::host::target::prefer_x11()
}

#[cfg(target_os = "linux")]
fn display_info_uses_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var("XDG_SESSION_TYPE").is_ok_and(|session| session.to_ascii_lowercase().contains("wayland"))
}

#[cfg(not(target_os = "linux"))]
fn display_info_uses_wayland() -> bool {
    false
}

/// `ViewportInfo::maximized` is intentionally not refreshed on macOS because winit's query can
/// deadlock there. AppKit's main-window signal remains current and is safe on the main UI thread.
fn native_window_maximized() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let mtm = objc2::MainThreadMarker::new()?;
        let windows = objc2_app_kit::NSApplication::sharedApplication(mtm).windows();
        root_window_zoom_state(windows.iter().map(|window| (window.title().to_string(), window.isZoomed())), filmcraft_ui_egui::os_window::name())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(false)
    }
}

#[cfg(any(target_os = "macos", test))]
fn root_window_zoom_state(windows: impl IntoIterator<Item = (String, bool)>, root_title: &str) -> Option<bool> {
    let mut matching = windows.into_iter().filter(|(title, _)| title == root_title);
    let (_, zoomed) = matching.next()?;
    matching.next().is_none().then_some(zoomed)
}

/// Who draws the main window's frame: the window opens with it (`native_options`) and the runtime is told it
/// (`app_creator`), so the header keeps the room of the macOS traffic lights over a full-size content view. Where
/// FilmCraft draws its own caption buttons they are the Windows family on every desktop.
fn frame_decision() -> craft::window::policy::Decision {
    let backend = craft::host::target::Backend::from_env();
    // FilmCraft's caption buttons are the Windows ones wherever it draws them (KDE and GNOME too): 46 points wide, the
    // bar's height, flush with the window's edge, a line, a square and a cross, Close red under the pointer.
    craft::window::policy::decide_for_family(
        craft::window::Prefix::new("FILMCRAFT"),
        backend,
        craft::window::policy::TitleBarPref::default(),
        craft::window::policy::CaptionFamily::Windows,
    )
}

/// What a Nightly window must say about the previous session (and that it cannot run the stable
/// updater). `shown` records that a window posted an earlier interruption's notice, so the record
/// is kept until someone has actually seen it.
#[derive(Clone)]
struct SessionNotice {
    previous_unclean: bool,
    warning: bool,
    shown: Arc<AtomicBool>,
}

/// What the OS asks of the app from outside: files to open and Quit. Only macOS asks (as Apple
/// events); elsewhere the files to open are arguments.
#[derive(Clone)]
struct OsRequests {
    intake: Rc<FileIntake>,
    /// The window's context, once it exists: a request wakes it.
    window: Arc<OnceLock<egui::Context>>,
}

impl OsRequests {
    fn new() -> Self {
        let window = Arc::new(OnceLock::<egui::Context>::new());
        let wake = window.clone();
        let (intake, _) = FileIntake::new(craft::host::Wake::new(move || {
            if let Some(ctx) = wake.get() {
                ctx.request_repaint();
            }
        }));
        Self { intake: Rc::new(intake), window }
    }

    /// The files the OS asked to open before the window existed (the double-click that launched the
    /// app). A Quit that came by then stays for the app's first pass.
    fn launch_files(&self, ctx: &egui::Context) -> Vec<String> {
        let _ = self.window.set(ctx.clone());
        let mut files = Vec::new();
        for request in self.intake.take() {
            match request {
                Intake::Open(paths) => files.extend(paths.into_iter().map(|path| path.to_string_lossy().into_owned())),
                Intake::Quit => self.intake.sender().quit(),
                Intake::Dropped { .. } | Intake::OpenFor { .. } | Intake::Bytes { .. } => {}
            }
        }
        files
    }
}

/// Creates the app once eframe has its window and graphics device; sets `created` when it runs,
/// and confirms the graphics mode once two frames have painted. The files the OS asked to open by
/// then open like the ones on the command line.
fn app_creator(
    launch: Launch,
    graphics: Arc<Mutex<Start>>,
    created: Arc<AtomicBool>,
    window_state_path: Option<std::path::PathBuf>,
    restored_window: Option<WindowState>,
    _restored_window_position: Option<[i32; 2]>,
    session_notice: Option<SessionNotice>,
    os_requests: OsRequests,
) -> eframe::AppCreator<'static> {
    let Launch { control, control_input_only, mut files, demo, project_folders, startup_flag, recover, data_dir, graphics: _ } = launch;
    Box::new(move |cc| {
        #[cfg(target_os = "windows")]
        if let (Some([x, y]), Some(window)) = (_restored_window_position, cc.winit_window()) {
            window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
        let wake = cc.egui_ctx.clone();
        let (files_service, panels): (craft::dialogs::service::FileService, craft::dialogs::service::FilePanels) =
            craft::dialogs::service::FileService::new(craft::host::Wake::new(move || wake.request_repaint()));
        let services = filmcraft_ui_egui::framework::HostServices {
            files: Arc::new(files_service),
            clipboard: craft::platform::clipboard::Clipboard::new(craft::platform::clipboard::SystemClipboard::new()),
        };
        filmcraft_ui_egui::framework::install(&cc.egui_ctx, filmcraft_ui_egui::os_window::app_id(), services, frame_decision())
            .map_err(|error| format!("the UI runtime could not be installed: {error}"))?;
        created.store(true, Ordering::Relaxed);
        // Start the control server before anything touches recovery state: `file.recover`
        // consumes its candidate, and an input-only session that must abort (no server) may not
        // take that step first, or the recovered work is lost (#3436).
        let control_port = control.port;
        let server = control_port.map(|_| control_server::start(&control, &cc.egui_ctx));
        if control_input_only && let Some((_, _, Some(why))) = &server {
            return Err(Box::new(control_server::ControlServerRequired(why.reason())));
        }
        // A fallback graphics mode says so in the window, with a button back to the default.
        let notice = {
            let graphics = lock_graphics(&graphics);
            graphics.degraded().then(|| filmcraft_ui_egui::graphics_notice::GraphicsNotice::new(graphics::label(graphics.mode()), graphics.resetter()))
        };
        let confirmed = AtomicBool::new(false);
        cc.egui_ctx.on_end_pass(
            "graphics-start",
            Arc::new(move |ui| {
                if ui.ctx().cumulative_frame_nr() >= 2 && !confirmed.swap(true, Ordering::Relaxed) {
                    lock_graphics(&graphics).confirm();
                }
            }),
        );
        // macOS colour-matches the picture to each display once its Metal layer says what it is
        // (sRGB); wgpu leaves it untagged and resets it on resize, so this runs every frame (#2115)
        cc.egui_ctx.on_end_pass(
            "display-color",
            Arc::new(|_| {
                filmcraft_platform::display_color::tag_windows_srgb();
            }),
        );
        let mut session = if project_folders { Session::local_folder_editor() } else { Session::default() };
        if let Some(dir) = data_dir.clone().or_else(default_data_dir) {
            let mut cfg = AutosaveConfig::new(dir);
            cfg.local_offset = local_offset;
            if let Err(e) = session.start_autosave(cfg) {
                log::warn!("auto-save and crash recovery unavailable: {e}");
            }
        }
        // voice-over recording reads the microphone through cpal
        session.voiceover.input = Some(Box::new(audio_in::CpalIn::new(&session.prefs.audio_hardware.device_class)));
        let launch_files = os_requests.launch_files(&cc.egui_ctx);
        // a window that takes control input only takes no files from outside
        if !control_input_only {
            files.extend(launch_files);
        }
        let (project, media) = args::project_and_media(&files);
        // only Open Most Recent looks for a recent project: checking one on an unreachable network
        // share can take a while, and other launches never use the answer
        let at_startup = session.prefs.general.at_startup.clone();
        let recent = (project.is_none() && media.is_empty() && !startup_flag && at_startup == "openMostRecent")
            .then(|| args::recent_project(&session.prefs.general.recent_projects, project_folders))
            .flatten();
        let start = args::startup(project.as_deref(), !media.is_empty(), demo, startup_flag, &at_startup, recent.as_deref());
        let mut open_error = None;
        match &start {
            args::Startup::Open(p) => {
                if let Err(e) = session.execute("file.open", json!({"path": p})) {
                    log::error!("{e}");
                    open_error = Some(e.to_string());
                }
            }
            args::Startup::Demo => {
                open_error = startup_error(session.execute("file.openDemoProject", json!({})));
            }
            args::Startup::Empty | args::Startup::Home => {}
        }
        // Home with no project open, when nothing else was asked for (a recovered project below shows instead).
        let mut show_home = start == args::Startup::Home;
        // what came with a project that can't be opened isn't for another one
        if !media.is_empty() && open_error.is_none() {
            open_error = startup_error(session.import_startup_media(&media));
        }
        if recover == Some(true) && !session.recovery_candidates().is_empty() {
            let id = session.recovery_candidates()[0].id.clone();
            let before = session.document_epoch;
            match session.execute("file.recover", json!({"id": id})) {
                Ok(r) => log::info!("recovered {r}"),
                Err(e) => log::error!("recovery failed: {e}"),
            }
            // The recovered project shows, even when recovery installed it and then failed to confirm its new copy.
            if session.document_epoch != before {
                show_home = false;
            }
        }
        session.memory_probe = Some(filmcraft_platform::memory::available_physical_memory);
        let mut app = FilmcraftApp::new(session, &cc.egui_ctx).with_file_panels(panels).with_os_requests(os_requests.intake);
        if let Some(path) = window_state_path.clone() {
            app = app.with_window_state(path, restored_window, native_window_maximized);
        }
        // a launch from Finder has no terminal to read it in
        if let Some(e) = open_error {
            app.status(e);
        }
        if show_home {
            app.show_home_without_project();
        } else if app.ui.mode == filmcraft_ui_egui::state::Mode::Home {
            // A project opened at launch shows in the editor, whatever page the last session left.
            app.ui.mode = filmcraft_ui_egui::state::Mode::Edit;
        }
        app.set_startup_update_check(session_notice.is_none());
        if let Some(health) = session_notice {
            // Updated by ArtCraft Launcher, never by the stable updater.
            app.disable_updates();
            if health.previous_unclean || health.warning {
                let message = if health.previous_unclean {
                    "The previous FilmCraft Nightly session did not finish normally. You can report a problem from About. No diagnostics have been sent."
                } else {
                    "FilmCraft Nightly could not record session health in its private profile. You can still edit, but abnormal-exit detection is unavailable."
                };
                let mut notice = filmcraft_ui_egui::notices::Notice::new(filmcraft_ui_egui::os_window::name(), vec![message.to_owned()]);
                // Cleared only once a kept pass drew the notice: closing before that keeps the
                // interruption record for the next launch instead of dropping it unseen.
                notice.shown = Some(health.shown.clone());
                app.notice = Some(notice);
            }
        }
        app.graphics_notice = notice;
        if recover == Some(false) {
            app = app.with_offer_recovery(false);
        }
        if let Some(rs) = cc.wgpu_render_state.clone()
            && std::env::var_os("FILMCRAFT_CPU_COMPOSITE").is_none()
        {
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            let resident_nv12 = filmcraft_platform::nvdec::vulkan::install(&rs.device, &rs.queue);
            app.set_wgpu(rs);
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            if let Some(enabled) = resident_nv12 {
                app.set_resident_nv12(enabled);
            }
        }
        // Keep device selection available even when the default device is unavailable.
        // Settings ▸ Audio Hardware is applied on the first frame (`apply_prefs`).
        app.audio = Some(Box::new(audio::CpalOut::new()));
        // The scrub grain gets its own output on its own thread (#2633): opening a device stream
        // can take ~0.6 s, which must never happen in a playhead-drag frame.
        let document_rate = app.session.active_sequence().map(|q| q.settings.sample_rate);
        app.scrub_out = Some(Box::new(audio::CpalScrubOut::new(&app.session.prefs.audio_hardware, document_rate)));
        if let Some((rx, listening, disabled)) = server {
            // A listener that failed to bind has nothing to hold open.
            if let Some(listening) = listening {
                app = app.with_control_listener(listening);
            }
            // A listener that never came up is reported where a user or agent will see it:
            // the status bar and `ui.inspect` → `control` (#3313).
            if let Some(port) = control_port {
                app.control_status = Some(filmcraft_ui_egui::ControlStatus { port, error: disabled.as_ref().map(control_server::DisabledWhy::reason) });
            }
            app = if control_input_only { app.with_control_input_only(rx) } else { app.with_control(rx) };
            // Each cause is shown in the app as a fully translated sentence (the English
            // `reason()` stays for the log and the input-only error).
            match &disabled {
                Some(control_server::DisabledWhy::Token) => {
                    app = app.with_control_notice(filmcraft_ui_egui::ControlNotice::Token);
                }
                Some(control_server::DisabledWhy::Bind { port, error }) => {
                    app = app.with_control_notice(filmcraft_ui_egui::ControlNotice::Bind { port: *port, error: error.clone() });
                }
                None => {}
            }
        }
        app.agents = agents(control_port, data_dir.clone().or_else(default_data_dir), &cc.egui_ctx);
        Ok(Box::new(app))
    })
}

/// Agents in the open window: while agents may use FilmCraft (Settings ▸ AI Integrations; with the
/// suite's `AI-MCP` flag the ArtCraft Launcher's switch, Settings › AI agents), the agent link serves the control channel for `filmcraft-cli mcp` and publishes
/// `agent-connection.json` in the data folder (`filmcraft_ui_egui::agents`). `--control` manages its
/// own server for the whole run instead. A Nightly build is not the app the launcher's switch names,
/// so it takes no agents this way.
fn agents(control_port: Option<u16>, data_dir: Option<std::path::PathBuf>, ctx: &egui::Context) -> filmcraft_ui_egui::agents::Agents {
    use craft::automation::agents::{AgentLink, AgentSwitch, remove_stale_connection};
    if launch_profile::current().is_nightly() {
        return Default::default();
    }
    // A file a crashed launch left behind names a port nothing serves.
    if let Some(dir) = &data_dir {
        remove_stale_connection(dir);
    }
    let wake = ctx.clone();
    // The launcher's app list names FilmCraft by its catalog id, the same as the Nightly profile's.
    let switch = AgentSwitch::watch(profile_root::APP_ID, move || wake.request_repaint());
    match control_port {
        Some(port) => filmcraft_ui_egui::agents::Agents::managed_by_launch(port, switch),
        None => filmcraft_ui_egui::agents::Agents::new(AgentLink::new(data_dir, format!("FilmCraft {}", version_text())), switch),
    }
}

/// The GPU export frame renderer (filmcraft-gpu's off-screen compositor behind filmcraft-export's
/// frame-renderer hook): exports with GPU rendering Auto composite on the GPU and fall back to the
/// CPU reference renderer wherever it cannot.
struct GpuFrameRenderer(filmcraft_gpu::ExportRenderer);

impl filmcraft_export::FrameRenderer for GpuFrameRenderer {
    fn render(
        &mut self,
        project: &filmcraft_project::Project,
        seq: filmcraft_project::ItemId,
        t: filmcraft_time::Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<filmcraft_render::Image> {
        self.0.render(project, seq, t, opts, sources)
    }

    fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
        self.0.caps()
    }

    fn render_rgba8(
        &mut self,
        project: &filmcraft_project::Project,
        seq: filmcraft_project::ItemId,
        t: filmcraft_time::Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.0.render_rgba8(project, seq, t, opts, sources)
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    fn render_gpu_rgba8(
        &mut self,
        project: &filmcraft_project::Project,
        seq: filmcraft_project::ItemId,
        t: filmcraft_time::Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<filmcraft_export::GpuRgba8Render> {
        Some(match self.0.render_gpu_rgba8(project, seq, t, opts, sources)? {
            filmcraft_gpu::ExportPicture::Resident { device, queue, texture } => {
                filmcraft_export::GpuRgba8Render::Resident(Box::new(NvencFrame(filmcraft_platform::nvenc::gpu::Frame { device, queue, texture })))
            }
            filmcraft_gpu::ExportPicture::Host(w, h, rgba) => filmcraft_export::GpuRgba8Render::Host(w, h, rgba),
        })
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
struct NvencFrame(filmcraft_platform::nvenc::gpu::Frame);

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
impl filmcraft_export::GpuRgba8Frame for NvencFrame {
    fn dimensions(&self) -> (u32, u32) {
        (self.0.texture.width(), self.0.texture.height())
    }

    fn encoder_input(&self) -> &dyn std::any::Any {
        &self.0
    }

    fn read_rgba8(&self) -> Option<Vec<u8>> {
        filmcraft_gpu::ExportRenderer::read_rgba8_texture(&self.0.device, &self.0.queue, &self.0.texture)
    }
}

fn register_gpu_frame_renderer() {
    filmcraft_export::register_frame_renderer(|| {
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        let renderer = filmcraft_gpu::ExportRenderer::new_with_shared_device(filmcraft_platform::nvenc::gpu::open_device)?;
        #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
        let renderer = filmcraft_gpu::ExportRenderer::new()?;
        Some(Box::new(GpuFrameRenderer(renderer)))
    });
}

/// Put the OS hardware video decoders in front of our own. Registered in a statement of its own:
/// a log macro does not evaluate its arguments while no logger takes its level, which left the
/// hardware decoders out of every run.
fn register_hardware_decoders() -> filmcraft_platform::Availability {
    let hardware = filmcraft_platform::register();
    log::info!("hardware decoding: {hardware:?}");
    hardware
}

/// Local UTC offset at a unix time (auto-save file names and recovery times use local time).
fn local_offset(unix: i64) -> i32 {
    chrono::Local.timestamp_opt(unix, 0).single().map(|d| d.offset().local_minus_utc()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    /// #1994: a saved rectangle replaces the default before native creation; agent windows keep
    /// the default and therefore cannot fight with the interactive user's window manager.
    #[test]
    fn saved_window_state_is_applied_only_when_requested() {
        let state = filmcraft_ui_egui::window_state::WindowState { width: 1280.0, height: 720.0, x: Some(80.0), y: Some(60.0), scale_factor: 1.0 };
        let displays =
            [super::DisplayBounds { rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];
        let restored = super::native_options(false, Some(state), Some(&displays));
        assert_eq!(restored.viewport.inner_size, Some(egui::vec2(1280.0, 720.0)));
        let viewport = match restored.window_builder {
            Some(hook) => hook(restored.viewport),
            None => restored.viewport,
        };
        assert_eq!(viewport.position, (!cfg!(target_os = "windows")).then_some(egui::pos2(80.0, 60.0)));

        let agent = super::native_options(true, None, None);
        assert_eq!(
            agent.viewport.inner_size,
            Some(egui::vec2(filmcraft_ui_egui::window_state::DEFAULT_WIDTH, filmcraft_ui_egui::window_state::DEFAULT_HEIGHT,))
        );
        assert_eq!(agent.viewport.position, None);
    }

    #[test]
    fn wayland_display_bounds_are_scaled_for_the_x11_window_backend() {
        assert_eq!(super::normalized_display_bounds(0.0, 0.0, 960.0, 540.0, 2.0, true), Some((0.0, 0.0, 1920.0, 1080.0)));
        assert_eq!(super::normalized_display_bounds(0.0, 0.0, 960.0, 540.0, 2.0, false), Some((0.0, 0.0, 960.0, 540.0)));
    }

    #[test]
    fn native_maximize_state_selects_only_the_filmcraft_root_window() {
        let windows = [("Floating panel".to_owned(), true), ("FilmCraft".to_owned(), false)];
        assert_eq!(super::root_window_zoom_state(windows, "FilmCraft"), Some(false));
        assert_eq!(super::root_window_zoom_state([("Floating panel".to_owned(), true)], "FilmCraft"), None);
        assert_eq!(super::root_window_zoom_state([("FilmCraft".to_owned(), true), ("FilmCraft".to_owned(), false)], "FilmCraft"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_restore_sets_physical_position_outside_the_viewport_builder() {
        let state = filmcraft_ui_egui::window_state::WindowState { width: 1000.0, height: 700.0, x: Some(1500.0), y: Some(100.0), scale_factor: 2.0 };
        let displays = [
            super::DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true },
            super::DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(1920.0, 0.0), egui::vec2(3840.0, 2160.0)), scale_factor: 2.0, primary: false },
        ];
        let options = super::native_options(false, Some(state), Some(&displays));

        assert_eq!(options.viewport.position, None);
        assert_eq!(state.physical_position(Some(&displays)), Some([3000, 200]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plain_tar_keeps_one_file_delimiter_and_all_literal_operands() {
        use crate::build_flavor::BuildFlavor::NightlyV1;
        use std::ffi::OsString;

        let root = craft::nightly::canonical_profile_root(crate::profile_root::APP_ID).unwrap();
        for (args, expected) in [
            (vec!["--", "--version"], vec!["--version"]),
            (vec!["--", "-V", "clip with spaces.mp4"], vec!["-V", "clip with spaces.mp4"]),
            (vec!["--", "--", "--demo"], vec!["--", "--demo"]),
            (vec!["cut.fcproj", "--", "other.mp4"], vec!["cut.fcproj", "other.mp4"]),
            (vec!["--"], vec![]),
        ] {
            let files = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            let argv = crate::launch_profile::launch_arguments(&root, &files);
            let launch = crate::launch_profile::parse_startup(NightlyV1, argv.clone()).unwrap();
            assert!(!launch.is_version_query());
            let tail = super::runnable_argv(false, argv, &launch);
            assert!(matches!(crate::args::parse(tail), Ok(crate::args::Cli::Run(l)) if l.files == expected));
        }
        // A packaged launcher already consumed the caller's first delimiter, and its own
        // separator is not a file: what follows stays as typed.
        let packaged = std::path::Path::new("/nightly-data/filmcraft-nightly/profile");
        let argv = crate::launch_profile::launch_arguments(packaged, &[OsString::from("--")]);
        let launch = crate::launch_profile::parse_startup(NightlyV1, argv.clone()).unwrap();
        assert!(matches!(crate::args::parse(super::runnable_argv(false, argv, &launch)), Ok(crate::args::Cli::Run(l)) if l.files.is_empty()));
    }

    /// Run from an app bundle, FilmCraft sets no runtime icon, so the Dock keeps the bundle's icon,
    /// including a custom one set in Finder (#4790); run unbundled, it sets its own.
    #[test]
    fn a_bundled_app_leaves_the_dock_icon_to_the_bundle() {
        use std::path::Path;
        assert!(super::leaves_icon_to_bundle(Some(Path::new("/Applications/FilmCraft.app/Contents/MacOS/FilmCraft"))));
        assert!(super::leaves_icon_to_bundle(Some(Path::new("/Users/x/Apps/My Film.APP/Contents/MacOS/FilmCraft"))));
        // unbundled (a development build, Linux, Windows, or no executable path): the app's own icon
        for exe in [Some(Path::new("/Users/x/filmcraft/target/release/filmcraft")), Some(Path::new("/usr/bin/filmcraft")), Some(Path::new("FilmCraft")), None] {
            assert!(!super::leaves_icon_to_bundle(exe), "{exe:?}");
        }
        // only the bundle layout counts
        assert!(!super::leaves_icon_to_bundle(Some(Path::new("/x/FilmCraft.app/MacOS/FilmCraft"))));
        assert!(!super::leaves_icon_to_bundle(Some(Path::new("/x/FilmCraft/Contents/MacOS/FilmCraft"))));
    }

    /// The repository's Linux wrappers forward the user's arguments behind their own `--`:
    /// GUI options given through them are still options, while the same text after
    /// ArtCraft Launcher's `--` names a file.
    #[test]
    fn wrapper_options_stay_options_and_launcher_option_like_names_stay_files() {
        use crate::build_flavor::BuildFlavor::NightlyV1;
        use std::ffi::OsString;

        let run = |root: &std::path::Path, user: &[&str]| {
            let user = user.iter().map(OsString::from).collect::<Vec<_>>();
            let argv = crate::launch_profile::launch_arguments(root, &user);
            let launch = crate::launch_profile::parse_startup(NightlyV1, argv.clone()).unwrap();
            match crate::args::parse(super::runnable_argv(false, argv, &launch)) {
                Ok(crate::args::Cli::Run(l)) => l,
                other => panic!("a nightly launch should start the app, got {other:?}"),
            }
        };
        let tar = craft::nightly::canonical_profile_root(crate::profile_root::APP_ID).unwrap();
        let packaged = std::path::Path::new("/nightly-data/filmcraft-nightly/profile");
        let launcher = std::path::Path::new(if cfg!(windows) { r"C:\NightlyData\profiles\filmcraft" } else { "/nightly-data/profiles/filmcraft" });
        // The wrappers are Linux's; elsewhere every root keeps the launcher's separator.
        for wrapper in [tar.as_path(), packaged].into_iter().filter(|_| cfg!(target_os = "linux")) {
            let l = run(wrapper, &["--graphics", "software", "--demo", "cut.fcproj"]);
            assert!(l.demo && l.graphics.is_some(), "{wrapper:?}");
            assert_eq!(l.files, ["cut.fcproj"], "{wrapper:?}");
            assert!(run(wrapper, &["--empty", "cut.fcproj"]).startup_flag, "{wrapper:?}");
        }
        let l = run(launcher, &["--graphics", "software", "--demo", "cut.fcproj"]);
        assert!(!l.demo && l.graphics.is_none());
        assert_eq!(l.files, ["--graphics", "software", "--demo", "cut.fcproj"]);
        // A first file named `--` survives the Launcher's own separator.
        assert_eq!(run(launcher, &["--"]).files, ["--"]);
    }

    /// A Launcher start hands `main` the profile's own tail: the raw argv (still holding
    /// `--launch-profile`/`--profile-root`) made `args::parse` exit 2 on every Nightly window.
    #[test]
    fn a_nightly_launch_parses_the_prepared_tail_and_not_the_launcher_protocol() {
        let os = |v: &[&str]| v.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        let root = if cfg!(windows) { r"C:\NightlyData\profiles\filmcraft" } else { "/nightly-data/profiles/filmcraft" };
        let argv = os(&["--launch-profile", "nightly-v1", "--profile-root", root, "--", "cut.fcproj", "clip with spaces.mp4"]);
        let launch = crate::launch_profile::parse_startup(crate::build_flavor::BuildFlavor::NightlyV1, argv.clone()).unwrap();
        let tail = super::runnable_argv(false, argv.clone(), &launch);
        assert_eq!(tail, os(&["--", "cut.fcproj", "clip with spaces.mp4"]));
        match crate::args::parse(tail) {
            Ok(crate::args::Cli::Run(l)) => assert_eq!(l.files, ["cut.fcproj", "clip with spaces.mp4"]),
            other => panic!("a nightly launch should start the app, got {other:?}"),
        }
        // Launcher version queries are handled before startup; a direct `-- --version` stays a file name.
        let query = craft::nightly::version_query_arguments(std::path::Path::new(root));
        let launch = crate::launch_profile::parse_startup(crate::build_flavor::BuildFlavor::NightlyV1, query).unwrap();
        assert!(launch.is_version_query());
        for name in ["--version", "-V", "--demo"] {
            let file = crate::launch_profile::launch_arguments(std::path::Path::new(root), &os(&[name]));
            let launch = crate::launch_profile::parse_startup(crate::build_flavor::BuildFlavor::NightlyV1, file.clone()).unwrap();
            assert!(!launch.is_version_query());
            assert!(matches!(crate::args::parse(super::runnable_argv(false, file, &launch)), Ok(crate::args::Cli::Run(l)) if l.files == [name]));
        }
        let direct_file = os(&["--", "--version"]);
        let launch = crate::launch_profile::parse_startup(crate::build_flavor::BuildFlavor::NightlyV1, direct_file.clone()).unwrap();
        assert!(!launch.is_version_query());
        assert!(matches!(crate::args::parse(super::runnable_argv(false, direct_file, &launch)), Ok(crate::args::Cli::Run(l)) if l.files == ["--version"]));
        // The graphics test child keeps its re-entry head (`--test-graphics-start <mode>` first);
        // the raw Launcher line stays what `args::parse` refuses.
        let child = os(&["--test-graphics-start", "default", "--launch-profile", "nightly-v1", "--profile-root", root, "--"]);
        let launch = crate::launch_profile::parse_startup(crate::build_flavor::BuildFlavor::NightlyV1, child[2..].to_vec()).unwrap();
        assert_eq!(super::runnable_argv(true, child.clone(), &launch), child);
        assert!(crate::args::parse(argv).is_err(), "the raw Launcher line is not a FilmCraft command line");
    }

    /// The double-click that launches the app comes before its window: its files are the launch's, and a Quit that came
    /// by then still quits once the app runs.
    #[test]
    fn the_os_requests_that_come_before_the_window_open_files_and_still_quit() {
        use craft::platform::open::Intake;
        let requests = super::OsRequests::new();
        let sender = requests.intake.sender();
        let cut = std::env::current_dir().unwrap().join("Cut.fcproj");
        sender.open(vec![cut.clone()]);
        sender.quit();
        let ctx = egui::Context::default();
        assert_eq!(requests.launch_files(&ctx), [cut.to_string_lossy()]);
        assert_eq!(requests.intake.take(), [Intake::Quit]);
        // later requests wake the window
        sender.open(vec![cut]);
        assert!(ctx.has_requested_repaint());
    }

    #[test]
    fn nightly_cli_overrides_are_refused_only_for_nightly_launches() {
        let parse_run = |argv: &[&str]| match crate::args::parse(argv.iter().map(std::ffi::OsString::from)) {
            Ok(crate::args::Cli::Run(launch)) => launch,
            other => panic!("expected Run launch, got {other:?}"),
        };
        let plain = parse_run(&["--empty"]);
        assert_eq!(super::nightly_cli_override_error(true, &plain), None);
        super::reject_nightly_cli_overrides(true, &plain);

        let stable_overrides = parse_run(&["--control", "9886", "--control-input-only", "--data-dir", "/tmp/stable"]);
        assert_eq!(super::nightly_cli_override_error(false, &stable_overrides), None);
        super::reject_nightly_cli_overrides(false, &stable_overrides);

        let control = parse_run(&["--control", "9886"]);
        assert!(super::nightly_cli_override_error(true, &control).unwrap().contains("control server"));

        let mut input_only = plain.clone();
        input_only.control_input_only = true;
        assert!(super::nightly_cli_override_error(true, &input_only).unwrap().contains("control server"));

        let data_dir = parse_run(&["--data-dir", "/tmp/custom"]);
        assert!(super::nightly_cli_override_error(true, &data_dir).unwrap().contains("--data-dir"));
    }

    /// Start-up registers the hardware decoders whether or not anything is logged (no logger is
    /// installed here, as in a normal run).
    #[test]
    fn startup_registers_the_hardware_decoders_without_a_logger() {
        assert!(!log::log_enabled!(log::Level::Info));
        let hardware = super::register_hardware_decoders();
        // always on macOS and Windows; on Linux when a VA-API driver or NVIDIA's driver (NVDEC) is there
        let expected = cfg!(any(target_os = "macos", target_os = "windows"))
            || (cfg!(target_os = "linux") && matches!(hardware, filmcraft_platform::Availability::Available(_)));
        assert_eq!(filmcraft_platform::registered(), expected, "{hardware:?}");
    }
}

#[cfg(test)]
mod startup_error_tests {
    use serde_json::json;

    /// `filmcraft --empty bad.mp4 missing.mov` used to open an empty project with no message at all.
    #[test]
    fn media_that_cannot_be_imported_at_launch_is_reported() {
        let mut session = filmcraft_engine::Session::default();
        let bad = std::env::temp_dir().join(format!("filmcraft-startup-missing-{}.mov", std::process::id()));
        let paths = vec![bad.to_string_lossy().to_string()];
        let message = super::startup_error(session.import_startup_media(&paths));
        assert!(message.is_some_and(|m| !m.is_empty()));
        assert!(super::startup_error(Ok(json!({}))).is_none());
    }

    /// A 16-bit mono PCM WAV file of `samples` silent samples.
    fn wav(samples: u32) -> Vec<u8> {
        let data = samples * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&48_000u32.to_le_bytes());
        b.extend_from_slice(&96_000u32.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data.to_le_bytes());
        b.resize(b.len() + data as usize, 0);
        b
    }

    /// `filmcraft --empty good.wav missing.mov`: the good file came in, `file.import` succeeded
    /// with an `errors` list, and the missing file was never mentioned (UI-4 follow-up).
    #[test]
    fn a_launch_import_that_partly_fails_reports_the_files_that_failed() {
        let dir = std::env::temp_dir().join(format!("filmcraft-startup-partial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.wav");
        std::fs::write(&good, wav(4800)).unwrap();
        let missing = dir.join("missing.mov");
        let paths = vec![good.to_string_lossy().to_string(), missing.to_string_lossy().to_string()];
        let mut session = filmcraft_engine::Session::default();
        let result = session.import_startup_media(&paths);
        let _ = std::fs::remove_dir_all(&dir);
        let imported = result.as_ref().map(|r| r["items"].as_array().map_or(0, Vec::len)).unwrap_or(0);
        assert_eq!(imported, 1, "the good file imports: {result:?}");
        let message = super::startup_error(result).expect("the failed file is reported");
        assert!(message.contains("missing.mov"), "{message}");
        assert!(!message.contains("good.wav"), "{message}");
    }
}

#[cfg(test)]
mod refusal_dialog_tests {
    use super::refusal_dialog;
    use crate::build_flavor::BuildFlavor;

    #[test]
    fn a_refusal_never_blocks_on_a_modal_before_the_event_loop_on_macos() {
        assert!(refusal_dialog(BuildFlavor::NightlyV1, true, false), "a desktop refusal still shows the box where one renders");
        assert!(!refusal_dialog(BuildFlavor::NightlyV1, true, true), "macOS has no run loop yet: the modal would hang");
        assert!(!refusal_dialog(BuildFlavor::NightlyV1, false, false), "a headless session has no box");
        assert!(!refusal_dialog(BuildFlavor::Stable, true, false), "only a nightly refusal explains itself in a box");
    }
}
