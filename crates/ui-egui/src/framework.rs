//! FilmCraft hosts the craft runtime from its own eframe `App` through the `craft::ui::shell::embed` hooks
//! (craft-libs docs/craft-framework.md, section 2.2): [`install`] once in the app creator, [`before_input`] in
//! `raw_input_hook`, [`close_path`] last in `logic` and [`before_ui`] first in `ui`.
//!
//! The runtime takes Tab, F6, Escape and the zoom keys from egui for the whole window. The app's own egui code reads
//! an Escape that no widget of its own had focus for through [`escape_pressed`] and [`take_window_cancel`], and
//! registers its timeline and monitors as the window's canvas with [`host_canvas`], which keeps Tab and the edit
//! chords in egui for it.

use std::sync::{Arc, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use craft::host::target::Backend;
use craft::host::target::ShellInfo;
use craft::host::{AppInfo, Host};
use craft::keymap::Overrides;
use craft::ui::InstallSpec;
use craft::ui::fonts::{I18nScripts, UiFonts};
use craft::ui::runtime::commands::{CommandInput, CommandSet as _, NavCommand};
use craft::ui::runtime::env::{Scale, SystemReader, system_appearance};
use craft::ui::runtime::focus::{KeepKeys, KeyUse};
use craft::ui::runtime::frame::{FrameInput, WindowInput};
use craft::ui::runtime::keys::{Intent, with_window_intents};
use craft::ui::shell::embed::{self, CloseDecision};
#[cfg(not(target_arch = "wasm32"))]
use craft::window::system::SystemWindows;
use craft::window::system::{NoWindows, WindowSystem};
use egui::{Context, Id, Key, Modifiers, Ui};

use crate::{FilmcraftApp, appearance, links, menus};

/// F6 and Shift+F6 stay keys of the app's own shortcut table (the keyboard editor offers them), so the runtime's
/// pane moves are unbound. The app registers them with its shortcuts, which fold them into the overrides they hand
/// the runtime.
pub(crate) fn fixed_overrides() -> Overrides {
    let mut overrides = Overrides::new();
    overrides.insert(NavCommand::NextPane.id(), Vec::new());
    overrides.insert(NavCommand::PreviousPane.id(), Vec::new());
    overrides
}

/// Installs the app's host (its name and version for the runtime's dialogs and the dock's words, and `files`) on
/// `ctx` unless the context has one. FilmCraft's own catalogs are not craft-i18n's, so the host carries none and the
/// framework's words are English.
fn install_host(ctx: &Context, files: Arc<dyn craft::host::Files>) {
    if Host::try_of_ctx(ctx).is_none() {
        Host::builder(AppInfo { id: "filmcraft", name: "FilmCraft", version: env!("CARGO_PKG_VERSION") }).files(files).install(ctx);
    }
}

/// Installs the runtime from `spec`; a context that has it already keeps it.
fn install_runtime(ctx: &Context, spec: InstallSpec) {
    match embed::install(ctx, spec, &UiFonts::new(&I18nScripts)) {
        Ok(_) | Err(craft::ui::InstallError::AlreadyInstalled) => {}
        Err(error) => log::warn!("the UI runtime could not be installed: {error}"),
    }
}

/// The file and clipboard services a window is handed: on the desktop, the web and in harnesses.
pub struct HostServices {
    /// The file service (pickers, reads and writes).
    pub files: Arc<dyn craft::host::Files>,
    /// The clipboard.
    pub clipboard: craft::platform::clipboard::Clipboard,
}

impl HostServices {
    /// No pickers (every pick answers cancelled; reads and writes go to the file system) and an in-memory
    /// clipboard, for harnesses.
    pub fn headless() -> Self {
        Self {
            files: Arc::new(craft::host::NoPickFiles::default()),
            clipboard: craft::platform::clipboard::Clipboard::new(craft::platform::clipboard::MemoryClipboard::default()),
        }
    }
}

/// Installs the runtime on the desktop app's context, with the platform's window services and the OS appearance
/// reader, then the suite's interface fonts; the app's own theme replaces them through `craft::ui::fonts::load` on
/// its first logic pass. Call it once from the app creator.
#[cfg(not(target_arch = "wasm32"))]
pub fn install(ctx: &Context, app_id: &str, services: HostServices) -> Result<(), craft::ui::InstallError> {
    let HostServices { files, clipboard } = services;
    install_host(ctx, files);
    let wake = ctx.clone();
    let spec = InstallSpec::new(ShellInfo::default().backend(Backend::from_env()), Arc::new(SystemWindows))
        .system(SystemReader::start(move || wake.request_repaint()))
        .clipboard(clipboard)
        .app_id(app_id);
    embed::install(ctx, spec, &UiFonts::new(&I18nScripts)).map(drop)
}

/// Installs the runtime on the web page's context, with the files and clipboard of the browser.
#[cfg(target_arch = "wasm32")]
pub fn install_web(ctx: &Context, services: HostServices) {
    let HostServices { files, clipboard } = services;
    install_host(ctx, files);
    let wake = ctx.clone();
    let mut spec = InstallSpec::new(ShellInfo::default(), Arc::new(NoWindows)).system(SystemReader::start(move || wake.request_repaint())).clipboard(clipboard);
    // the page holds a dropped file by reference until import resolves it
    spec.drops_by_reference = true;
    install_runtime(ctx, spec);
}

/// Installs the runtime with no window services: the web shell, and every test harness that runs the app's UI.
/// A context that has the runtime already keeps it.
pub fn install_headless(ctx: &Context) {
    install_headless_with(ctx, Arc::new(NoWindows), HostServices::headless());
}

/// The one start of the global font catalog, with `filmcraft_text`'s bundled faces added (pf.A4).
pub fn start_font_catalog(fonts: craft::font_catalog::app::AppFonts) -> &'static Arc<craft::font_catalog::Catalog> {
    static STARTED: OnceLock<&'static Arc<craft::font_catalog::Catalog>> = OnceLock::new();
    STARTED.get_or_init(|| {
        let catalog = craft::font_catalog::app::start(fonts);
        let limits = craft::font_catalog::Limits::default();
        for face in [
            filmcraft_text::fonts::INTER_REGULAR,
            filmcraft_text::fonts::INTER_MEDIUM,
            filmcraft_text::fonts::INTER_SEMIBOLD,
            filmcraft_text::fonts::INTER_BOLD,
            filmcraft_text::fonts::INTER_ITALIC,
            filmcraft_text::fonts::JETBRAINS_MONO_REGULAR,
            filmcraft_text::fonts::NOTO_SERIF_REGULAR,
        ] {
            if let Err(error) = catalog.add_bytes(face.to_vec(), craft::font_catalog::Source::Bundled, &limits) {
                log::warn!("a bundled font face was not added to the catalog: {error}");
            }
        }
        catalog
    })
}

/// [`install_headless`] with the window system `system`: a harness that scripts the OS (the desktop pointer of a drag
/// that crosses into a panel's own OS window) installs a `craft::window::system::FakeSystem`.
pub fn install_headless_with(ctx: &Context, system: Arc<dyn WindowSystem>, services: HostServices) {
    let HostServices { files, clipboard } = services;
    start_font_catalog(craft::font_catalog::app::AppFonts::default());
    install_host(ctx, files);
    install_runtime(ctx, InstallSpec::new(ShellInfo::default(), system).clipboard(clipboard));
}

/// From `raw_input_hook`, before each frame: the app's theme mode and interface scale, its host and the bindings it
/// keeps for itself. The interface scale is egui's zoom factor as the app last set it (Settings ▸ Appearance ▸ UI
/// Scale, View ▸ Reset Interface Zoom, [`zoom_keys`]); the runtime writes it back unchanged. With
/// `--control-input-only` the runtime drops the window system's input of the OS windows it hosts (a floated panel);
/// the app's `raw_input_hook` drops the main window's.
pub fn before_input(ctx: &Context, app: &mut FilmcraftApp) {
    let host = Host::try_of_ctx(ctx);
    let system = system_appearance(ctx);
    embed::before_input(ctx, |output| {
        app.fired.extend(output.fired);
        links::drain_open_requests(app, ctx, output.opened, output.open_failures);
        let mut commands = CommandInput::new();
        match menus::catalog(app) {
            Ok(catalog) => commands = commands.catalog(catalog),
            Err(error) => app.ui.status = error.to_string(),
        }
        let states = menus::command_states(app);
        if *app.command_states != states {
            app.command_states.edit(|held| *held = states);
        }
        let commands = commands.states(&app.command_states).overrides(app.session.shortcuts.overrides_for_current()).paste_reads_clipboard(true);
        let mut root = appearance::root_env(app.theme.accepted(), &system, &app.session.prefs.appearance.highlight_color).scale(Scale::new(ctx.zoom_factor()));
        if let Some(theme) = app.theme.theme(root.theme_id()) {
            root = root.library_theme(Arc::new(theme));
        }
        let mut input = FrameInput::new(root).commands(commands);
        if let Some(host) = host {
            input = input.host(host);
        }
        if app.control_input_only {
            input = input.window_input(WindowInput::Dropped);
        }
        input
    });
}

/// How many events of one frame's raw input came after its first pointer press: the runtime gives a pass at most one
/// press, as its last pointer event, and holds those events for the front of the next frame's input.
#[derive(Clone, Copy, Default)]
struct PressSuffix {
    frame: u64,
    len: usize,
}

/// The records of the last two frames that ran the input hook, oldest first: the frame after a press reads the
/// press frame's record after its own hook has written the newer one.
#[derive(Clone, Copy, Default)]
struct PressSuffixes([Option<PressSuffix>; 2]);

fn press_suffix_id() -> Id {
    Id::unique("filmcraft-press-suffix")
}

/// Last in `raw_input_hook`: records how many of the frame's events follow its first pointer press, so
/// [`held_press_suffix`] can tell them, at the front of the next frame, from events that arrived in that frame.
/// A second hook call in the same frame (eframe's hidden logic ticks) keeps the longer count.
pub fn note_press_suffix(ctx: &Context, events: &[egui::Event]) {
    let len = events.iter().position(|event| matches!(event, egui::Event::PointerButton { pressed: true, .. })).map_or(0, |at| events.len() - at - 1);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        let records = data.get_temp_mut_or_default::<PressSuffixes>(press_suffix_id());
        match &mut records.0[1] {
            Some(current) if current.frame == frame => current.len = current.len.max(len),
            _ => records.0 = [records.0[1], Some(PressSuffix { frame, len })],
        }
    });
}

/// Whether the V key is held down, as the raw input showed it, for [`restore_dropped_paste_press`].
#[derive(Clone, Copy, Default)]
struct VDown(bool);

fn v_down_id() -> Id {
    Id::unique("filmcraft-v-down")
}

/// With no text on the system clipboard, egui-winit drops the Ctrl+V press but still passes its release: put the
/// press back before the release, so Paste can paste files or an image (#611). A `Paste` event with Ctrl or Cmd held
/// is the press of that chord, so its release is not a dropped one.
pub fn restore_dropped_paste_press(ctx: &Context, raw: &mut egui::RawInput) {
    let mut down = ctx.data(|data| data.get_temp::<VDown>(v_down_id())).unwrap_or_default().0;
    let mut modifiers = raw.modifiers;
    let mut at = 0;
    while at < raw.events.len() {
        match raw.events[at].clone() {
            egui::Event::ModifiersChanged(m) => modifiers = m,
            egui::Event::Key { key: egui::Key::V, pressed, modifiers: m, .. } => {
                if !pressed && !down {
                    raw.events.insert(
                        at,
                        egui::Event::Key {
                            key: egui::Key::V,
                            physical_key: Some(egui::Key::V),
                            pressed: true,
                            repeat: false,
                            modifiers: m | egui::Modifiers::COMMAND,
                        },
                    );
                    at += 1;
                }
                down = pressed;
            }
            egui::Event::Paste(_) | egui::Event::PasteImage(_) if modifiers.command => down = true,
            _ => {}
        }
        at += 1;
    }
    ctx.data_mut(|data| data.insert_temp(v_down_id(), VDown(down)));
}

/// The Ctrl+wheel events of one frame's raw input, as they arrived: the runtime's input hook folds a smooth one into
/// `Event::Zoom` off macOS (craft-libs `ui-contract/src/runtime/egui/input.rs`, `fold_legacy_pinch`), at
/// `exp(scroll_zoom_speed × points)`, and the app reads Ctrl+wheel as its own (Timeline sideways, monitor zoom at
/// its own rate). Fallback until the pin carries the framework fix; it goes at that repin.
#[derive(Clone, Default)]
struct CtrlWheels {
    frame: u64,
    wheels: Vec<egui::Event>,
}

fn ctrl_wheels_id() -> Id {
    Id::unique("filmcraft-ctrl-wheels")
}

/// Last in `raw_input_hook`: records the frame's Ctrl+wheel events (synthetic ones included) before the runtime's
/// input hook can fold them into a zoom, for [`folded_ctrl_wheels`].
pub fn note_ctrl_wheels(ctx: &Context, events: &[egui::Event]) {
    let frame = ctx.cumulative_frame_nr();
    let wheels: Vec<egui::Event> = events
        .iter()
        .filter(|event| matches!(event, egui::Event::MouseWheel { modifiers, .. } if modifiers.ctrl && !modifiers.alt && !modifiers.shift))
        .cloned()
        .collect();
    ctx.data_mut(|data| {
        // a second hook call in the same frame (eframe's hidden logic ticks) sees the same input again
        let record = data.get_temp_mut_or_default::<CtrlWheels>(ctrl_wheels_id());
        if record.frame != frame || wheels.len() > record.wheels.len() {
            *record = CtrlWheels { frame, wheels };
        }
    });
}

/// The Ctrl+wheel events of this frame that the runtime turned into `Event::Zoom`: those the input hook saw that
/// are no longer among the pass's `events`. Empty when `events` carry no zoom, so a device's own pinch stays a
/// pinch (the runtime folds nothing when a zoom arrived as one).
pub fn folded_ctrl_wheels(ctx: &Context, events: &[egui::Event]) -> Vec<egui::Event> {
    if !events.iter().any(|event| matches!(event, egui::Event::Zoom(_))) {
        return Vec::new();
    }
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| data.get_temp::<CtrlWheels>(ctrl_wheels_id()))
        .filter(|record| record.frame == frame)
        .map(|record| record.wheels.into_iter().filter(|wheel| !events.contains(wheel)).collect())
        .unwrap_or_default()
}

/// What the wheel and the trackpad did this frame.
pub(crate) struct WheelInput {
    /// Scroll in points (wheel lines and pages converted), positive = content moves right / down.
    pub(crate) delta: egui::Vec2,
    /// Pinch factor (1 = none).
    pub(crate) pinch: f32,
    /// A command or Ctrl modifier came with a wheel event.
    pub(crate) command: bool,
    /// An Alt modifier came with a wheel event.
    pub(crate) alt: bool,
    /// A Shift modifier came with a wheel event.
    pub(crate) shift: bool,
}

// PLAN: callers of `wheel_input` move to `crate::framework::wheel_input` (timeline-w11 `interact.rs`, timeline-w9 `timeline.rs:50`, shell-w12 `dock.rs`, monitors-w11 `monitor_view.rs`)
/// The wheel events of this frame, read from the events themselves: egui turns Cmd + wheel into a
/// zoom and Shift + wheel into a sideways scroll before anyone asks, and the Timeline has its own
/// meaning for both. The modifiers are those of the events (a script's wheel carries its own).
pub(crate) fn wheel_input(ctx: &Context) -> WheelInput {
    // Off macOS the runtime folds a smooth Ctrl+wheel into a zoom event; those zooms are read as the
    // Ctrl+wheel they were ([`folded_ctrl_wheels`]).
    let zoomed = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Zoom(_))).then(|| i.events.clone()));
    let folded = zoomed.map(|events| folded_ctrl_wheels(ctx, &events)).unwrap_or_default();
    ctx.input(|i| {
        let mut w = WheelInput { delta: egui::Vec2::ZERO, pinch: 1.0, command: false, alt: false, shift: false };
        for e in i.events.iter().chain(&folded) {
            match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } => {
                    let points = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => 400.0,
                    };
                    if delta.x.is_finite() && delta.y.is_finite() {
                        w.delta += *delta * points;
                    }
                    w.command |= modifiers.command || modifiers.mac_cmd || modifiers.ctrl;
                    w.alt |= modifiers.alt;
                    w.shift |= modifiers.shift;
                }
                egui::Event::Zoom(_) if !folded.is_empty() => {}
                egui::Event::Zoom(z) if z.is_finite() && *z > 0.0 => w.pinch *= *z,
                _ => {}
            }
        }
        w
    })
}

fn raw_escape_id() -> Id {
    Id::unique("filmcraft-raw-escape")
}

/// First in `raw_input_hook`: with no text on the system clipboard the host drops the Ctrl+V press but still passes
/// its release (#611). A V release with no press before it gets its press back, with the command modifier, so Paste
/// can paste files or an image. `v_down` carries whether V is held from frame to frame.
pub fn restore_paste_press(v_down: &mut bool, raw_input: &mut egui::RawInput) {
    let command =
        raw_input.modifiers.command || raw_input.events.iter().any(|event| matches!(event, egui::Event::ModifiersChanged(modifiers) if modifiers.command));
    let mut swallowed = None;
    for event in &raw_input.events {
        match event {
            egui::Event::Key { key: Key::V, pressed, modifiers, .. } => {
                if !pressed && !*v_down {
                    swallowed = Some(*modifiers);
                }
                *v_down = *pressed;
            }
            egui::Event::Paste(_) | egui::Event::PasteImage(_) if command => *v_down = true,
            _ => {}
        }
    }
    if let Some(modifiers) = swallowed {
        raw_input.events.push(egui::Event::Key {
            key: Key::V,
            physical_key: Some(Key::V),
            pressed: true,
            repeat: false,
            modifiers: modifiers | Modifiers::COMMAND,
        });
    }
}

/// Last in `raw_input_hook`: records whether the frame's raw input carries an Escape press, before the runtime's key
/// stage routes it, for [`escape_arrived`]. An Escape over a press the runtime counts as captured (one that went down
/// in a dock group) cancels that press and reaches neither egui's input nor the window's intents, but the app's own
/// value drag under the same press still takes its edits back on it, as before the runtime (#580).
pub fn note_escape(ctx: &Context, events: &[egui::Event]) {
    if events.iter().any(|event| matches!(event, egui::Event::Key { key: Key::Escape, pressed: true, repeat: false, .. })) {
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|data| data.insert_temp(raw_escape_id(), frame));
    }
}

/// Whether this frame's raw input carried an Escape press ([`note_escape`]), whoever the runtime routed it to.
pub fn escape_arrived(ctx: &Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| data.get_temp::<u64>(raw_escape_id())) == Some(frame)
}

/// How many events at the front of this pass's input are the held suffix of the previous frame's press: they came
/// in the press's batch, after it. Zero when the previous frame had no press, or nothing after it.
pub fn held_press_suffix(ctx: &Context) -> usize {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| data.get_temp::<PressSuffixes>(press_suffix_id()))
        .and_then(|records| records.0.into_iter().flatten().find(|suffix| frame == suffix.frame.wrapping_add(1)))
        .map_or(0, |suffix| suffix.len)
}

/// First in `ui`, each pass: hands the runtime the root's native window (eframe's `Frame`).
#[cfg(not(target_arch = "wasm32"))]
pub fn before_ui(ctx: &Context, frame: &eframe::Frame) {
    embed::before_ui(ctx, frame);
}

/// Last in `logic`: the root window's close path. Quitting with unsaved changes asks to save them first, and the
/// window stays open while the question shows.
pub fn close_path(ctx: &Context, app: &mut FilmcraftApp) {
    if ctx.input(|input| input.viewport().close_requested()) || app.save_prompt.is_some() {
        for test in [
            "quit_save_keeps_the_prompt_when_no_dialog_can_open",
            "quit_save_waits_for_a_save_dialog_answered_later",
            "a_late_save_answer_finishes_the_newest_prompt_and_only_for_its_project",
        ] {
            eprintln!(
                "DIAG {test}: close_path close_requested={} prompt={:?} pending_pick={} dirty={} confirmed={}",
                ctx.input(|input| input.viewport().close_requested()),
                app.save_prompt.as_ref().map(|p| p.after.clone()),
                app.pending_pick(),
                app.session.is_dirty(),
                app.quit_confirmed
            );
        }
    }
    embed::logic(ctx, || if crate::panels::save_prompts::intercept_quit(app, ctx) { CloseDecision::Hold } else { CloseDecision::Close });
}

/// Registers the app's own egui view `id`, drawn in this pass, as the window's document canvas. Tab stays in
/// egui's input for it, as before the runtime. It lists no edit command: the app reads none of Undo, Select All or
/// Delete from egui for its views, so those chords fire as commands. Call it each pass the view shows.
pub fn host_canvas(ctx: &Context, id: Id) {
    craft::ui::runtime::focus::host_canvas(ctx, id, KeyUse::CANVAS.with_keep(KeepKeys::Tab));
}

/// Whether Escape was pressed in this pass: in egui's input while one of the app's widgets has focus, else as the
/// window's cancel that no framework component took. Reads without taking, so every reader of the pass sees it:
/// `Intents::take` inside the offer would also take the Escape lent from the focused stop, even when the offer
/// returns `false`, and the next reader would miss it.
pub fn escape_pressed(ctx: &Context) -> bool {
    if ctx.input(|input| input.key_pressed(Key::Escape)) {
        return true;
    }
    let mut cancel = false;
    with_window_intents(ctx, false, |intents| {
        cancel = intents.untaken(&Intent::Cancel);
        false
    });
    cancel
}

/// A value drag that Escape cancels (#580), for a slider's `resp`: the press keeps `before` under `id`, and once an
/// Escape arrives during the drag `value` holds `before` until the release. Whether the drag was escaped. The runtime
/// can take an Escape (as the cancel of a press in a dock group) without ending egui's physical drag, so the
/// cancellation is remembered until the pointer is actually released.
pub fn escape_cancels_drag(ctx: &Context, resp: &egui::Response, id: Id, before: f32, value: &mut f32) -> bool {
    let escape_id = id.with("escaped");
    if resp.drag_started() {
        ctx.data_mut(|d| {
            d.insert_temp(id, before);
            d.remove::<bool>(escape_id);
        });
    }
    let in_drag = resp.dragged() || resp.drag_stopped();
    if in_drag && (escape_pressed(ctx) || escape_arrived(ctx)) {
        ctx.data_mut(|d| d.insert_temp(escape_id, true));
    }
    let escaped = in_drag && ctx.data(|d| d.get_temp::<bool>(escape_id)).unwrap_or(false);
    if escaped && let Some(start) = ctx.data(|d| d.get_temp::<f32>(id)) {
        *value = start;
    }
    if resp.drag_stopped() {
        ctx.data_mut(|d| {
            d.remove::<f32>(id);
            d.remove::<bool>(escape_id);
        });
    }
    escaped
}

/// Takes this pass's Escape: egui's, while one of the app's widgets has focus, else the window's cancel that no
/// framework component took. Whether there was one.
pub fn take_window_cancel(ctx: &Context) -> bool {
    ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) || with_window_intents(ctx, false, |intents| intents.take(Intent::Cancel))
}

/// Whether a widget has the keyboard, so the app's shortcuts leave the keys to it: one of the app's own egui widgets
/// has egui's focus, or a framework stop that types (a text field, a shortcut recorder) has the runtime's. The runtime
/// also keeps egui's focus on its other stops (a dock tab, a dialog button) and on the canvas registered with
/// [`host_canvas`] once a press reached them; the app's shortcuts still run then, as they did before the runtime,
/// when a click on a panel left no egui widget focused. The runtime gives each of the app's own focusable widgets a
/// stop of its own too (`Stop::automatic`, with a pointer control's keys): such a widget reads its keys from egui, so
/// it has the keyboard whatever keys that stop names (the Program monitor's text layer editor takes the arrows, Home
/// and Enter; the Project search field its Undo).
fn keyboard_taken(ctx: &Context) -> bool {
    if !ctx.memory(|memory| memory.focused().is_some()) {
        return false;
    }
    match craft::ui::runtime::focus::focused_rec(ctx) {
        Some(rec) => rec.stop.automatic() || craft::ui::runtime::focus::takes_letters(&rec.stop.keys),
        None => true,
    }
}

/// Whether a field other than `except` has the keyboard: `keyboard_taken`, where the app's checks that "a field is
/// being edited" read egui's focus. The runtime keeps egui's focus on its own stops (a dock tab, the canvas a click
/// reached) where the app had none before, and those are no field.
pub fn field_focused(ctx: &Context, except: Option<Id>) -> bool {
    match ctx.memory(|memory| memory.focused()) {
        None => false,
        Some(id) if Some(id) == except => false,
        Some(_) => keyboard_taken(ctx),
    }
}

/// Gives `ui` the app's own egui style, for panel bodies and the group view: the pin lays them out in the dock's style.
pub fn app_style(ui: &mut Ui) {
    ui.set_style(ui.ctx().global_style());
}

/// Cmd+Plus (or Cmd+=), Cmd+Minus and Cmd+0 zoom the interface, at the end of the app's UI so its own shortcuts
/// take those chords first. The runtime turns egui's own keyboard zoom off; these are its steps.
pub fn zoom_keys(ctx: &Context) {
    use egui::gui_zoom::kb_shortcuts::{ZOOM_IN, ZOOM_IN_SECONDARY, ZOOM_OUT, ZOOM_RESET};
    if ctx.input_mut(|input| input.consume_shortcut(&ZOOM_RESET)) {
        ctx.set_zoom_factor(1.0);
        return;
    }
    if ctx.input_mut(|input| input.consume_shortcut(&ZOOM_IN) || input.consume_shortcut(&ZOOM_IN_SECONDARY)) {
        egui::gui_zoom::zoom_in(ctx);
    }
    if ctx.input_mut(|input| input.consume_shortcut(&ZOOM_OUT)) {
        egui::gui_zoom::zoom_out(ctx);
    }
}
