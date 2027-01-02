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
use craft::host::{AppIconSource, AppInfo, Host};
use craft::keymap::Overrides;
use craft::ui::InstallSpec;
use craft::ui::fonts::{I18nScripts, UiFonts};
use craft::ui::runtime::commands::{CommandInput, CommandSet as _, NavCommand};
use craft::ui::runtime::env::{Scale, SystemReader, system_appearance};
use craft::ui::runtime::focus::{KeepKeys, KeyUse};
use craft::ui::runtime::frame::{FrameInput, WindowInput};
use craft::ui::runtime::keys::{Intent, with_window_intents};
use craft::ui::shell::embed::{self, CloseDecision};
use craft::window::policy::Decision;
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
    // Register before the runtime splits wheel input among scroll panes.
    ctx.plugin_or_default::<crate::panels::timeline::HeaderWheel>();
    if Host::try_of_ctx(ctx).is_none() {
        // The 128 px app icon: the update dialogs show it beside the name, as production did.
        Host::builder(AppInfo { id: "filmcraft", name: "FilmCraft", version: env!("CARGO_PKG_VERSION") })
            .app_icon(AppIconSource::new(include_bytes!("../../../assets/app-icon/hicolor/128x128/apps/ai.storyteller.filmcraft.png")))
            .files(files)
            .install(ctx);
    }
}

/// Installs the runtime from `spec`; a context that has it already keeps it.
fn install_runtime(ctx: &Context, spec: InstallSpec) {
    match embed::install(ctx, spec, &UiFonts::new(&I18nScripts)) {
        Ok(_) | Err(craft::ui::InstallError::AlreadyInstalled) => {}
        Err(error) => log::warn!("the UI runtime could not be installed: {error}"),
    }
    dialog_look(ctx);
}

/// Production's dialogs have no close x in their title: Escape and Cancel close them.
fn dialog_look(ctx: &Context) {
    craft::ui::dialog::set_close_button(ctx, false);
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
/// its first logic pass. `frame` is the decision the main window was opened with: the title bar reserves the room
/// of the macOS traffic lights (an inset frame) and draws the caption buttons of an integrated one from it. Call it
/// once from the app creator.
#[cfg(not(target_arch = "wasm32"))]
pub fn install(ctx: &Context, app_id: &str, services: HostServices, frame: Decision) -> Result<(), craft::ui::InstallError> {
    let HostServices { files, clipboard } = services;
    install_host(ctx, files);
    let wake = ctx.clone();
    // The main window opens on X11 wherever `prefer_x11` holds (`AppSpec::prefer_x11_for_drops`), XWayland included.
    // `Backend::from_env` says Wayland whenever `WAYLAND_DISPLAY` is set, and the runtime then keeps floating panels
    // inside the main window, though this X11 window reports its position and could give them OS windows of their own.
    let backend = if craft::host::target::prefer_x11() { Backend::X11 } else { Backend::from_env() };
    let spec = InstallSpec::new(ShellInfo::default().backend(backend), Arc::new(SystemWindows))
        .system(SystemReader::start(move || wake.request_repaint()))
        .clipboard(clipboard)
        .app_id(app_id)
        .frame(frame);
    embed::install(ctx, spec, &UiFonts::new(&I18nScripts))?;
    #[cfg(target_os = "linux")]
    ctx.add_plugin(FullscreenCursor { backend, active: false });
    dialog_look(ctx);
    Ok(())
}

// If the desktop loses the cursor while the editor fills the screen, refresh the
// selected system cursor once on entry or return, after the runtime has resolved painted tools.
#[cfg(target_os = "linux")]
struct FullscreenCursor {
    backend: Backend,
    active: bool,
}

#[cfg(target_os = "linux")]
impl egui::Plugin for FullscreenCursor {
    fn debug_name(&self) -> &'static str {
        "filmcraft.fullscreen_cursor"
    }

    fn input_hook(&mut self, _ctx: &Context, input: &mut egui::RawInput) {
        // A leave and return can arrive together. Remember the loss before a discarded layout
        // takes the events, and let the final pass decide whether the cursor should be visible.
        if input.viewport_id == egui::ViewportId::ROOT && input.events.iter().any(|e| matches!(e, egui::Event::PointerGone | egui::Event::WindowFocused(false)))
        {
            self.active = false;
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        if ctx.viewport_id() != egui::ViewportId::ROOT || ctx.will_discard() {
            return;
        }
        let active = ctx.input(|i| i.focused && i.viewport().fullscreen == Some(true) && i.pointer.hover_pos().is_some());
        if std::mem::replace(&mut self.active, active) || !active {
            return;
        }
        if ctx.output(|o| o.cursor_icon == egui::CursorIcon::None || o.cursor_image.is_some()) {
            return;
        }
        // winit's X11 backend ignores a repeat of its cached visibility. A transition reapplies
        // the selected icon. Wayland reapplies it directly.
        if self.backend == Backend::X11 {
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
    }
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

/// Installs the runtime with no window services, for every test harness that runs the app's UI: a link it opens
/// reaches no browser ([`headless_link`]), and the app's time is the time the harness steps, however long a step takes
/// (`keeps_stepped_time`). A context that has the runtime already keeps it.
pub fn install_headless(ctx: &Context) {
    install_headless_with(ctx, Arc::new(NoWindows), HostServices::headless());
}

/// The one start of the global font catalog, with `filmcraft_text`'s bundled faces and the craft-fonts this build
/// embedded ([`filmcraft_text::fonts::CRAFT_FONTS`], empty without `CRAFT_FONTS_DIR`) added, so the Font pickers list
/// every family titles draw with, as `filmcraft_text`'s own list did before the framework's catalog took over. A
/// system copy of the same face is listed once.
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
        // read in place from the binary: the CJK faces are tens of megabytes
        for font in filmcraft_text::fonts::CRAFT_FONTS {
            if let Err(error) = catalog.add_static(font.bytes, craft::font_catalog::Source::Bundled) {
                log::warn!("the craft-fonts face {} {} was not added to the catalog: {error}", font.family, font.style);
            }
        }
        catalog
    })
}

/// A harness's link opener: the link counts as opened and nothing is started, so a run never opens browser tabs on
/// a desktop, and a machine without a URL handler (`xdg-open`) does not turn every opened link into the failed-link
/// dialog. The command that opens a link reports its URL either way.
fn headless_link(url: &str) -> Result<(), String> {
    log::debug!("headless: not opening {url}");
    Ok(())
}

/// [`install_headless`] with the window system `system`: a harness that scripts the OS (the desktop pointer of a drag
/// that crosses into a panel's own OS window) installs a `craft::window::system::FakeSystem`.
/// As with [`install_headless`], the app on `ctx` keeps the harness's stepped time even if `ctx` already has the runtime.
pub fn install_headless_with(ctx: &Context, system: Arc<dyn WindowSystem>, services: HostServices) {
    install_headless_framed(ctx, system, services, None);
}

/// [`install_headless_with`] for a main window opened with the frame `frame` decided, as [`install`] tells the
/// desktop app's: a harness checks the header under each platform's frame (the macOS traffic lights' room).
/// As with [`install_headless`], the app on `ctx` keeps the harness's stepped time even if `ctx` already has the runtime.
pub fn install_headless_framed(ctx: &Context, system: Arc<dyn WindowSystem>, services: HostServices, frame: Option<Decision>) {
    let HostServices { files, clipboard } = services;
    start_font_catalog(craft::font_catalog::app::AppFonts::default());
    install_host(ctx, files);
    let mut spec = InstallSpec::new(ShellInfo::default(), system).clipboard(clipboard).open_links(headless_link);
    if let Some(frame) = frame {
        spec = spec.frame(frame);
    }
    install_runtime(ctx, spec);
    ctx.data_mut(|data| data.insert_temp(stepped_time_id(), true));
}

fn stepped_time_id() -> Id {
    Id::unique("filmcraft-stepped-time")
}

/// Whether the app on `ctx` takes its time from egui's passes alone: a harness installed through
/// [`install_headless_framed`] steps a simulated clock, and a step that takes longer in real time than it simulates
/// must not move playback and deadlines by the real time.
pub(crate) fn keeps_stepped_time(ctx: &Context) -> bool {
    ctx.data(|data| data.get_temp(stepped_time_id())).unwrap_or(false)
}

/// From `raw_input_hook`, before each frame: the app's theme mode and interface scale, its host and the bindings it
/// keeps for itself. The interface scale is egui's zoom factor as the app last set it (Settings ▸ Appearance ▸ UI
/// Scale, View ▸ Increase, Decrease and Reset Interface Zoom); the runtime writes it back unchanged. With
/// `--control-input-only` the runtime drops the window system's input of the OS windows it hosts (a floated panel);
/// the app's `raw_input_hook` drops the main window's.
pub fn before_input(ctx: &Context, app: &mut FilmcraftApp) {
    let host = Host::try_of_ctx(ctx);
    let system = system_appearance(ctx);
    embed::before_input(ctx, |output| {
        app.fired.extend(output.fired);
        // Paste and Paste Insert stay disabled while FilmCraft's own clipboard is empty, as the menu shows them, but
        // their keys still paste files or an image from the system clipboard in the Timeline and the Project panel
        // (#611); `menus::route` tries the system clipboard first and otherwise says why nothing was pasted. Ripple
        // Delete is disabled with nothing selected, but its key still deletes the clip under the playhead when the
        // preference asks for it (`keys::apply_key_rules`).
        let pastes: Vec<_> = output
            .declined
            .into_iter()
            .filter(|fired| {
                menus::pastes_system_media(app, fired.command.id.as_ref()) || (fired.command.id == "edit.rippleDelete" && app.playhead_ripple_delete_enabled())
            })
            .collect();
        app.fired.extend(pastes);
        links::drain_open_requests(app, ctx, output.opened, output.open_failures);
        let mut commands = CommandInput::new();
        // The catalog is rebuilt only when its generation moves (shortcuts, language, source history): every input
        // hook asks for it.
        let generation = menus::catalog_generation(app);
        let cached = app.catalog_cache.as_ref().filter(|(at, _)| *at == generation).map(|(_, catalog)| catalog.clone());
        match cached.map_or_else(|| menus::catalog(app), Ok) {
            Ok(catalog) => {
                app.catalog_cache = Some((generation, catalog.clone()));
                commands = commands.catalog(catalog);
            }
            Err(error) => app.ui.status = error.to_string(),
        }
        let states = menus::command_states(app);
        if *app.command_states != states {
            app.command_states.edit(|held| *held = states);
        }
        let commands = commands.states(&app.command_states).overrides(app.session.shortcuts.overrides_for_current()).paste_reads_clipboard(true);
        let mut root = appearance::app_root_env(app, &system).scale(Scale::new(ctx.zoom_factor()));
        if let Some(theme) = app.theme.theme(root.theme_id()) {
            root = root.library_theme(Arc::new(theme));
        }
        let mut input = FrameInput::new(root).commands(commands);
        if let Some(host) = host {
            input = input.host(host);
        }
        // An agent-driven session, or a file dialog that holds the app modal (#2018): the window system's input is
        // dropped, injected input and window facts (a close request: Quit works) stay.
        if app.control_input_only || app.dialog_holds_input() {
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

/// With no text on the system clipboard, egui-winit drops the Ctrl+V press but still passes its release: put an
/// empty `Paste` back before the release, so Paste can paste files or an image (#611). A `Paste` event with Ctrl or Cmd held
/// is the press of that chord, so its release is not a dropped one.
pub fn restore_dropped_paste_press(ctx: &Context, raw: &mut egui::RawInput) {
    let mut down = ctx.data(|data| data.get_temp::<VDown>(v_down_id())).unwrap_or_default().0;
    let mut modifiers = ctx.input(|input| input.modifiers);
    let mut at = 0;
    while at < raw.events.len() {
        match raw.events[at].clone() {
            egui::Event::ModifiersChanged(m) => modifiers = m,
            egui::Event::Key { key: egui::Key::V, pressed, modifiers: m, .. } => {
                if !pressed && !down && (m.command || modifiers.command) {
                    // The runtime reads a clipboard event, not the chord's key press, as the paste of a chord a text
                    // field could own: an empty one fires Paste with no text, and the app reads the clipboard.
                    raw.events.insert(at, egui::Event::Paste(String::new()));
                    at += 1;
                }
                down = pressed;
            }
            // An image paste arrives with no key press of its chord: put the press before it, so the
            // chord fires Paste and the image goes with that command.
            egui::Event::PasteImage(_) if modifiers.command && !down => {
                raw.events.insert(at, egui::Event::Key { key: egui::Key::V, physical_key: Some(egui::Key::V), pressed: true, repeat: false, modifiers });
                at += 1;
                down = true;
            }
            egui::Event::Paste(_) | egui::Event::PasteImage(_) if modifiers.command => down = true,
            _ => {}
        }
        at += 1;
    }
    ctx.data_mut(|data| data.insert_temp(v_down_id(), VDown(down)));
}

fn raw_escape_id() -> Id {
    Id::unique("filmcraft-raw-escape")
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
        // The runtime gives each of the app's own focusable widgets a stop of its own (`Stop::automatic`), which
        // still reads its keys from egui, as it did when it had no stop.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn fullscreen_cursor_recovers_when_the_pointer_or_focus_returns() {
        use egui::{CursorIcon, Event, RawInput, ViewportCommand, ViewportId};

        for backend in [Backend::X11, Backend::Wayland] {
            let ctx = Context::default();
            ctx.add_plugin(FullscreenCursor { backend, active: false });
            let batch = |fullscreen, focused, events, icon| {
                let mut input = RawInput { focused, events, ..Default::default() };
                input.viewports.entry(ViewportId::ROOT).or_default().fullscreen = Some(fullscreen);
                let output = ctx.run_ui(input, |ui| {
                    // A first layout can request the arrow before the tool hides it on the shown pass.
                    if ui.ctx().current_pass_index() == 0 {
                        ui.ctx().request_discard("settle layout");
                    } else {
                        ui.ctx().set_cursor_icon(icon);
                    }
                });
                assert_eq!(output.platform_output.cursor_icon, icon);
                let mut visibility = Vec::new();
                for command in &output.viewport_output[&ViewportId::ROOT].commands {
                    if let ViewportCommand::CursorVisible(visible) = command {
                        visibility.push(*visible);
                    }
                }
                output.drop_without_applying_deltas();
                visibility
            };

            let pass = |fullscreen, focused, event, icon| batch(fullscreen, focused, vec![event], icon);
            let moved = || Event::PointerMoved(egui::pos2(20.0, 30.0));
            let icon = CursorIcon::PointingHand;
            let recover = if backend == Backend::X11 { vec![false, true] } else { vec![true] };
            assert!(pass(false, true, moved(), icon).is_empty());
            assert_eq!(pass(true, true, moved(), icon), recover);
            assert!(pass(true, true, moved(), icon).is_empty());
            assert!(pass(true, true, Event::PointerGone, icon).is_empty());
            assert_eq!(pass(true, true, moved(), icon), recover);
            assert!(pass(true, false, Event::WindowFocused(false), icon).is_empty());
            assert_eq!(pass(true, true, moved(), icon), recover);
            assert!(pass(true, true, Event::PointerGone, icon).is_empty());
            assert!(pass(true, true, moved(), CursorIcon::None).is_empty());
            assert!(pass(true, true, moved(), icon).is_empty(), "the changed icon already restores the system cursor");

            // The pointer or focus may leave and return between two rendered frames.
            let pointer = batch(true, true, vec![Event::PointerGone, moved()], icon);
            let focus = batch(true, true, vec![Event::WindowFocused(false), Event::WindowFocused(true)], icon);
            assert_eq!([pointer, focus], [recover.clone(), recover]);
            assert!(batch(true, true, vec![moved(), moved()], icon).is_empty());
            assert!(batch(true, true, vec![Event::PointerGone, moved()], CursorIcon::None).is_empty());
        }
    }

    /// The Font pickers list the craft-fonts families (AutoCraft review of #5581: `start_font_catalog` added only the
    /// bundled faces, so a family titles draw with was missing from every picker), each once, and titles draw them.
    /// Skipped without craft-fonts.
    #[test]
    fn the_font_catalog_lists_the_craft_fonts_families() {
        if filmcraft_text::fonts::CRAFT_FONTS.is_empty() {
            eprintln!("SKIPPED: built without craft-fonts (set CRAFT_FONTS_DIR to run)");
            return;
        }
        let catalog = start_font_catalog(craft::font_catalog::app::AppFonts::default());
        let families = catalog.families();
        let drawn: Vec<String> = filmcraft_text::picker_families().into_iter().map(|(family, _)| family).collect();
        for font in filmcraft_text::fonts::CRAFT_FONTS {
            let listed = families.iter().filter(|f| f.eq_ignore_ascii_case(font.family)).count();
            assert_eq!(listed, 1, "{} is listed once in {families:?}", font.family);
            assert!(catalog.styles(font.family).iter().any(|s| s.style.eq_ignore_ascii_case(font.style)), "{} {}", font.family, font.style);
            assert!(drawn.iter().any(|f| f.eq_ignore_ascii_case(font.family)), "titles draw {}", font.family);
        }
    }
}
