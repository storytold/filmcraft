//! The FilmCraft egui frontend.
//!
//! Thin by design: all project changes go through `filmcraft_engine::Session::execute`; this crate
//! owns only presentation state ([`state::UiState`]), GPU textures, the playback clock and the
//! control-channel handlers. Swap it for another toolkit without touching the engine.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

/// FilmCraft as craft-update knows it, with its 128 px icon and accent colour: the update
/// prompt shows both, and an AppImage's menu entry gets the icon.
#[cfg(not(target_arch = "wasm32"))]
pub const UPDATE_APP: craft_update::app::App = craft_update::app::App {
    icon_png: Some(include_bytes!("../../../assets/app-icon/hicolor/128x128/apps/ai.storyteller.filmcraft.png")),
    accent: Some([0x8b, 0x5c, 0xf6]),
    ..craft_update::suite::FILMCRAFT
};

/// Raises a deliberate fault for the crash-recovery tests.
#[allow(dead_code)] // P3(shell-w7): sh.A18
#[expect(clippy::panic, reason = "the fault the crash-recovery tests inject on purpose (R-q383)")]
pub(crate) fn injected_fault(what: &str) -> ! {
    panic!("{what}")
}

/// A literal UI string in the language the interface is drawn in (`i18n::t`). Only literals: the
/// i18n tests read every `tl!` literal in the crate and require a Spanish translation for it.
macro_rules! tl {
    ($s:literal) => {
        $crate::i18n::t($s)
    };
}

/// A translated template with `{name}` placeholders filled in, for text that `format!` would build.
/// After the template literal come the values: `n = count`, or just `gain` for a variable of the
/// same name. Values are formatted with `Display`; the translation may reorder placeholders.
macro_rules! tlf {
    (@v $k:ident = $v:expr) => {
        $v
    };
    (@v $k:ident) => {
        $k
    };
    ($s:literal $(, $k:ident $(= $v:expr)?)* $(,)?) => {
        $crate::i18n::fmt($crate::i18n::t($s), &[$((stringify!($k), ToString::to_string(&tlf!(@v $k $(= $v)?)).as_str())),*])
    };
}

pub mod appearance;
pub mod automation;
pub mod brand;
pub mod calc;
pub mod capture;
mod cjk;
pub mod control;
pub mod control_holds;
pub mod crash;
pub mod credits;
pub mod dock;
mod dock_ui;
mod drag;
pub mod exit_hook;
mod legacy_dropdown;
/// Thumbnail textures kept before the least recently used are freed (each is up to 320 px wide).
const MAX_THUMB_TEXTURES: usize = 512;

pub mod frames;
pub mod framework;
pub mod graphics_notice;
pub mod header;
pub mod i18n;
pub mod icons;
pub mod ime_composer;
mod ime_reset;
pub mod jobs;
pub mod links;
mod menu_model;
pub mod menus;
pub mod native_dialogs;
pub mod notices;
pub mod os_window;
pub mod panels;
pub mod perf;
#[cfg(not(target_arch = "wasm32"))]
pub mod play_ahead;
mod rtl;
pub mod scrub;
pub mod sequence_tabs;
mod shuttle;
pub mod source_playback;
pub mod state;
pub mod theme;
mod theme_favorites;
pub mod updates_ui;
mod value_edit;
pub mod widgets;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use egui::ime_context::ImeTarget;
use egui::{TextureHandle, TextureOptions};
use filmcraft_engine::{Services, Session};
use filmcraft_time::Tick;
use serde_json::{Value, json};

pub use control::ControlRequest;
use dock::{LayoutExt as _, PanelKind};
use frames::{FrameKey, FrameServer, Target};
use native_dialogs::FileDialog;
use state::UiState;
use theme::{ThemeKind, Tokens};

mod app;
mod audio;
mod gpu;
mod hooks;
mod raw_input;

use audio::shuttle_mix_rate;
pub use audio::{AUDIO_RETRY_S, AUDIO_STALL_S, playback_mix};
pub use gpu::{gpu_compositor_unsupported, software_rasterizer};
pub use hooks::{AudioDevices, AudioOut, ClipboardMedia, HostHooks, RelinkHint, SystemThemeFn};
pub(crate) use raw_input::drop_native_input;

pub use ime_reset::install_ime_reset_callbacks;
pub(crate) use native_dialogs::EXPORT_SAVE_DIALOGS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialog {
    About,
    Shortcuts,
    NewSequence,
    /// Settings (Preferences window; page in `UiState::settings`).
    Preferences,
    /// "Recover unsaved changes from `<time>`?" (shown at startup when a dead session left some).
    Recovery,
    /// "Are you sure you want to discard your changes?" (File ▸ Revert).
    RevertConfirm,
    /// Clip ▸ Audio Gain… (G).
    AudioGain,
    /// Sequence ▸ Delete Tracks….
    DeleteTracks,
    /// Sequence ▸ Add Tracks….
    AddTracks,
    /// Sequence ▸ Sequence Settings….
    SequenceSettings,
    /// Set Transition Duration (double-click a transition in the Timeline).
    TransitionDuration,
    /// Clip Mismatch Warning: the first clip put in an empty sequence doesn't match its settings
    /// (Settings ▸ Timeline ▸ Show Clip Mismatch Warning dialog; `panels::clip_mismatch`).
    ClipMismatch,
}

#[derive(Default)]
pub struct Playback {
    pub playing: bool,
    pub speed: f64,
    pub looping: bool,
    /// Monotonic host time (s) and timeline tick when playback (re)started.
    anchor_time: f64,
    anchor_tick: Tick,
    /// Audio frames played at anchor (when the audio clock drives).
    pub audio_clock: bool,
    /// A Text to Speech preview owns the audio output (it plays without `playing`).
    pub tts_preview: bool,
    /// The audio clock's last reading and when (monotonic host s) it last moved: a device that stops
    /// consuming samples hands the clock back to the wall clock (see [`AUDIO_STALL_S`]).
    audio_seen: (u64, f64),
    /// When playback lost its output (a failed open or a dead stream), when it is opened again
    /// (monotonic host s; 0 = not retrying). Pause/play proves a fresh stream works, so a stream the
    /// device keeps dropping is reopened on a timer (see [`AUDIO_RETRY_S`]).
    audio_retry_at: f64,
    /// Audio underruns for the current (or last) play (desktop: sound is mixed ahead).
    #[cfg(not(target_arch = "wasm32"))]
    pub audio_stats: std::sync::Arc<play_ahead::AudioStats>,
    /// Shown / dropped frame accounting for the current (or last) play.
    pub meter: frames::PlaybackMeter,
    /// Waiting for the first frames before starting the clock: when the wait began (monotonic host time,
    /// s; negative = not yet stamped), and whether the Program monitor has them ready.
    pub preroll: Option<f64>,
    pub preroll_ready: bool,
    /// The window was hidden (occluded/minimized) since the monitor last refreshed.
    pub hidden: bool,
    /// Forward playback stops here (Play In to Out, Play from Playhead to Out Point).
    pub stop_at: Option<Tick>,
    /// Resting playhead for an inclusive marked range; unlike stop_at, this
    /// names the last visible frame, not the following playback boundary.
    pub rest_at: Option<Tick>,
    /// Where the Timeline draws the playhead while playing, and when (monotonic host s): it moves
    /// with the wall clock every frame and eases toward the playback clock, so it glides instead
    /// of jumping a frame at a time or by a device buffer. The session playhead stays on the
    /// frame shown.
    smooth_playhead: Option<(Tick, f64)>,
}

/// Incoming composition identity for the Program monitor. Interrupted compositions remain
/// Stale until the matching opaque native reset fence; output or old terminal input is not
/// acknowledgement. The retired origin and current destination live in the UI reset adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImeComposition {
    Active(ImeTarget),
    TerminalPending(ImeTarget),
    Stale,
}

/// Why the control server is not serving although `--control` was given, for the status bar
/// (#3436). The UI translates each cause as a whole sentence; the desktop app maps its
/// `control_server::DisabledWhy` onto this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlNotice {
    /// `FILMCRAFT_CONTROL_TOKEN` is missing or malformed. (A bind failure is only logged until
    /// #3318 reworks port-collision reporting.)
    Token,
}

/// A file drop claimed by a native Timeline viewport, ready for the next root input pass.
struct NativeTimelineDrop {
    paths: Vec<String>,
    point: egui::Pos2,
    viewport: egui::ViewportId,
}

pub struct FilmcraftApp {
    pub session: Session,
    /// Commands the framework fired in the last frame, moved in by `framework::before_input` and
    /// drained once per frame by `handle_shortcuts`.
    #[allow(dead_code)] // P3(shell-w7): sh.A4
    pub(crate) fired: Vec<craft_ui::runtime::commands::Fired>,
    /// The undo mark of each running value gesture, forgotten when it ends.
    #[allow(dead_code)] // P3(shell-w7): sh.A21
    pub(crate) edit_marks: HashMap<craft_behavior::GestureId, filmcraft_engine::UndoMark>,
    /// What a capture holds in place of the live values.
    #[allow(dead_code)] // P3(shell-w7): sh.A21
    pub holds: control_holds::CaptureHolds,
    /// The relink command and its params of a web Locate pick; never saved.
    #[allow(dead_code)] // P3(shell-w7): sh.A21
    pub(crate) pending_relink: Option<(String, serde_json::Value)>,
    /// Whether the startup recovery offer is still to be shown.
    #[allow(dead_code)] // P3(shell-w7): sh.A21
    pub(crate) offer_recovery: bool,
    /// The control channel the automation interface serves (`sh.A9`).
    #[allow(dead_code)] // P3(shell-w6): sh.A9
    pub(crate) control: Option<craft::automation::ControlChannel>,
    /// The menu bar the framework draws, rebuilt when the commands change.
    #[allow(dead_code)] // P3(shell-w9): sh.A21
    pub(crate) menu_bar: craft_ui::contract::Tracked<craft::menu::MenuBar>,
    /// The native menu on platforms that have one.
    #[allow(dead_code)] // P3(shell-w9): sh.A21
    pub native_menu: Option<craft::menu::NativeMenu>,
    /// The intake of OS open requests, set by the web `start` (`None` by default).
    #[allow(dead_code)] // P3(shell-w10): sh.A21
    pub(crate) intake: Option<craft::platform::open::IntakeSender>,
    /// Where the app colour editor gets its system panel from.
    #[allow(dead_code)] // P3(widgets-w6): sh.A21
    pub color_panel: widgets::color_picker::ColorPanelSource,
    /// The one app-held system colour panel the app colour editor lends to its picker.
    #[allow(dead_code)] // P3(widgets-w6): wd.A26
    pub color_panel_slot: Option<craft::color_ui::SystemPanel>,
    /// The open Save changes prompt.
    #[allow(dead_code)] // P3(dialogs-w10): sh.A21
    pub(crate) save_prompt: Option<panels::save_prompts::SavePrompt>,
    /// The Keyboard Shortcuts dialog's state.
    #[allow(dead_code)] // P3(shell-w9): sh.A21
    pub(crate) shortcuts_dialog: craft::menu::shortcuts::DialogState,
    /// The open Delete Redoable prompt.
    #[allow(dead_code)] // P3(panels-w9): sh.A21
    pub(crate) history_prompt: Option<craft_ui::dialog::DialogId>,
    /// The open hosted forms.
    #[allow(dead_code)] // P3(dialogs-w3): sh.A21
    pub(crate) forms: panels::command_forms::OpenForms,
    /// The mask pen in progress.
    #[allow(dead_code)] // P3(effects-w12): sh.A21
    pub(crate) mask_pen: Option<panels::masks::MaskPen>,
    /// The armed eyedropper.
    #[allow(dead_code)] // P3(monitors-w10): sh.A21
    pub(crate) eyedropper: panels::eyedropper::EyedropperSession,
    /// The graphics tools' state.
    #[allow(dead_code)] // P3(graphics-w5): sh.A21
    pub(crate) graphics_tools: panels::graphics::GraphicsTools,
    /// The suite's theme store.
    #[allow(dead_code)] // P3(shell-w16): sh.A21
    pub(crate) theme: craft::theme_store::SuiteClient,
    pub ui: UiState,
    pub tokens: Tokens,
    pub frames: Arc<FrameServer>,
    pub playback: Playback,
    pub source_playback: source_playback::SourcePlayback,
    pub audio: Option<Box<dyn AudioOut>>,
    /// Audio during scrubbing (#211), on its own output so opening it never waits for the device
    /// (#2633). Falls back to `audio` when the platform layer installs none (headless tests).
    pub scrub_out: Option<Box<dyn scrub::ScrubOut>>,
    /// The sequence sample rate `scrub_out` was last configured for (`sync_scrub_output`).
    pub(crate) scrub_rate: Option<u32>,
    /// The sequence the open scrub stream's fill was built for (`sync_scrub_output`).
    pub(crate) scrub_sequence: Option<filmcraft_project::ItemId>,
    /// Audio during scrubbing (#211).
    pub scrub: scrub::ScrubAudio,
    pub hooks: HostHooks,
    pub dialog: Option<Dialog>,
    pub(crate) updates_rt: updates_ui::Runtime,
    pub file_dialogs: panels::file_dialogs::FileDialogState,
    /// The native file dialog the host is showing ([`Self::pick`]).
    native_dialog: Option<native_dialogs::PendingDialog>,
    /// A save dialog's answer waiting for Replace or Cancel ([`native_dialogs`]).
    overwrite_prompt: Option<native_dialogs::PendingOverwrite>,
    pub auto: automation::Registry,
    /// Bumped when the custom text edit target is (re)created, a sequence/document context
    /// changes, or a control request replaces `gfxEdit`. It is the replacement epoch of the
    /// otherwise stable sequence/clip/component owner.
    pub(crate) ime_replacement_epoch: u64,
    /// The composition in flight (including an empty preedit awaiting its terminal event), or a
    /// tombstone for a composition whose target was replaced or caret/focus was interrupted.
    pub(crate) ime_composition: Option<ImeComposition>,
    ime_reset: ime_reset::State,
    ime_composition_viewport: Option<egui::ViewportId>,
    /// The input method at the Program monitor's text caret: event order, the keys it uses, the
    /// marked text drawn on the video until it commits, and the published IME descriptor.
    pub(crate) ime_composer: crate::ime_composer::Composer,
    /// The edit target `ime_composer` was made for; another target gets a new composer, so a
    /// new IME context.
    pub(crate) ime_composer_target: Option<ImeTarget>,
    /// The editor drawn in this pass; the end-of-pass check runs after control drain.
    pub(crate) ime_drawn_editor: Option<panels::graphics::DrawnImeEditor>,
    /// Project document generation last seen by the UI (the engine bumps it on replacement).
    ime_document_epoch: u64,
    /// Active sequence last seen by the UI; `sequence.close` need not emit `OpenSequence`.
    ime_active_sequence: Option<filmcraft_project::ItemId>,
    /// Viewports the Program monitor's editor published in, released when the app exits.
    ime_viewports: Vec<egui::ViewportId>,
    /// Named textures (monitors, thumbnails) with the key they show.
    textures: HashMap<String, (FrameKey, TextureHandle)>,
    /// The UI pass each thumbnail texture was last used in: thumbnails beyond
    /// [`MAX_THUMB_TEXTURES`] are freed, least recently used first (#1682).
    thumb_used: HashMap<String, u64>,
    control_rx: Option<Receiver<ControlRequest>>,
    /// Why the control server is not serving although `--control` was given (a malformed
    /// `FILMCRAFT_CONTROL_TOKEN`, a port that cannot be bound): shown whenever the status bar is
    /// idle (#3436). It is also in `filmcraft.log`; `None` when the server is running.
    pub(crate) control_notice: Option<ControlNotice>,
    /// The workspace the dock area shows: `ui.dock` stays the saved source of truth, and this
    /// follows it (`dock_ui::sync_live`). One `Arc` across frames, so an idle pass reads no spec.
    pub(crate) dock_live: Arc<dock::Workspace>,
    /// The panels' specs the dock area reads (titles, window kinds).
    pub(crate) dock_specs: craft_ui::contract::Tracked<dock_ui::FilmSpecs>,
    /// The OS windows the floating windows showed in last pass, by a panel of each.
    pub(crate) dock_windows: Vec<(PanelKind, egui::ViewportId)>,
    /// Where the dock area floated panels last pass, for docking commands run outside it.
    pub(crate) dock_float_space: Option<craft_ui::docking::FloatSpace<PanelKind>>,
    /// The panel the app brought forward since the last dock pass (the last applied Activate): the
    /// next pass asks the dock area to focus it once, which raises its floating window.
    pub(crate) dock_focus: Option<PanelKind>,
    /// Explicit automation mode: native widget input and native menu commands are excluded.
    pub(crate) control_input_only: bool,
    /// Set while a control-channel `engine.execute` runs: a command whose menu form opens a
    /// dialog to ask for parameters runs the engine command instead (an agent cannot see or
    /// close a dialog; `ui.menu.invoke` keeps the menu behaviour, #1540).
    pub(crate) engine_call: bool,
    /// Backend focus before synthetic input changes egui's effective focus for this frame.
    pub(crate) native_window_focused: Option<bool>,
    /// Modifiers owned by an in-flight control gesture, carried between its input frames.
    synthetic_modifiers: egui::Modifiers,
    /// Requests waiting for the UI to show an element: (request, give-up time).
    deferred: Vec<(ControlRequest, f64)>,
    /// Control requests that need a fresh layout/response; processed only in a real UI pass.
    ui_requests: Vec<(ControlRequest, f64)>,
    last_ui_time: f64,
    pub(crate) synthetic: Vec<egui::Event>,
    /// One synthetic step handed to `raw_input_hook` but not yet consumed by a real UI pass.
    /// Hidden `run_logic` callbacks do not process raw input: the same step is offered again until
    /// an actual pass consumes it, rather than being dropped or advancing the queue.
    synthetic_pending_step: Option<Vec<egui::Event>>,
    /// The pending step is already present in the `RawInput` the eframe integration preserves
    /// across hidden logic ticks. Appending it again on the next hook would duplicate it.
    synthetic_step_offered: bool,
    /// Same for the `ModifiersChanged`/focus boundary events, which hidden ticks would otherwise
    /// accumulate without bound.
    synthetic_modifiers_offered: bool,
    /// An image delivered by `Event::PasteImage` for the paste action this frame. Native and web
    /// hosts deliver the bytes in the event; re-reading the OS clipboard can see a different image
    /// (or none, on the web), so the menu path consumes this payload first.
    pub(crate) pasted_image: Option<std::sync::Arc<egui::ColorImage>>,
    /// Monotonic host clock for playback, deadlines and hidden work. Never `ctx.input(i.time)`.
    clock_start: web_time::Instant,
    /// The latest time egui itself reported for a layout pass. Native and web hosts supply a
    /// monotonic wall clock; deterministic harnesses supply their own stepped clock. Taking the
    /// later of this and the host clock keeps simulated tests on their clock while a hidden
    /// logic tick (whose `InputState::time` is stale) still advances by host time.
    ui_clock: f64,
    /// Non-negative `ui_clock - host_elapsed`, captured on the first real UI pass. Native eframe
    /// starts its `RawInput::time` at its own integration beginning, which can precede
    /// `clock_start`; without this offset, `max` would hold `now()` at the stale UI time during
    /// hidden logic and then jump by the startup offset when the next UI pass arrives.
    ui_clock_offset: Option<f64>,
    #[cfg(test)]
    test_now: Option<f64>,
    /// The mouse press in progress (its start time) and the undo history when it began, for Escape
    /// to take back what the press changed (#580).
    value_press: Option<(f64, filmcraft_engine::UndoMark)>,
    /// Escape was pressed during the current press in pass 0; apply the rollback after the final
    /// non-discarded UI pass (pass 1+ has no key event to re-read).
    escape_cancel: bool,
    /// BS.1770 loudness of the programme as it plays, and the next sample position to feed.
    pub(crate) loudness: Option<(filmcraft_audio_dsp::LoudnessMeter, i64)>,
    /// Status message last shown and when it first appeared (messages expire after a few seconds).
    status_seen: (String, f64),
    /// Admitted `ui.screenshot` requests and their completion slots.
    pub(crate) shots: capture::Shots,
    /// Fresh raw-input surface geometry, refreshed in `raw_input_hook` for UI and logic callbacks.
    pub(crate) capture_geometry: Option<capture::CaptureGeometry>,
    pub(crate) capture_epoch: u64,
    /// A paused monitor drew a stand-in (nearest cached) picture last frame: its exact frame is
    /// still decoding.
    pub(crate) monitor_inexact: bool,
    /// Per monitor: the frames it asked for on its latest paused passes, oldest first (stand-ins
    /// while the newest renders, see `panels::monitor`).
    pub(crate) monitor_asked: HashMap<String, std::collections::VecDeque<FrameKey>>,
    /// The frame whose picture the Program monitor drew last: the frame due, or its stand-in.
    pub(crate) program_shown: Option<FrameKey>,
    /// Consecutive frames the timeline zoom / scroll has been at rest. `ui.elements` answers from
    /// the frame before the last one, so its timeline rects are final from 2 on.
    pub(crate) timeline_still: u32,
    input_waiters: Vec<Sender<Value>>,
    styled: bool,
    /// A panic in the UI pass, shown in an error window until dismissed (see [`crash`]).
    pub ui_error: Option<String>,
    /// The window runs in a fallback graphics mode (set by the desktop host): a notice with a
    /// button back to the default mode (see [`graphics_notice`]).
    pub graphics_notice: Option<graphics_notice::GraphicsNotice>,
    /// A plain notice the host posts (Nightly session health), shown above the status bar
    /// until dismissed (see [`notices`]). Not a modal: a Launcher start has nobody to dismiss one.
    pub notice: Option<notices::Notice>,
    /// Fault injection for robustness tests: the next UI pass panics.
    #[doc(hidden)]
    pub panic_next_frame: bool,
    /// The next close request quits without asking to save (Save / Don't Save was chosen in the
    /// quit prompt, or the control channel's `app.quit`).
    pub quit_confirmed: bool,
    fonts_ready: bool,
    pub integrated_titlebar: bool,
    pub last_timeline_width: f32,
    /// The sequence whose view `ui.timeline` holds, and that view as it was last exchanged with
    /// `session.state.timeline_views` (see `sync_timeline_view`).
    timeline_view_of: Option<filmcraft_engine::project::ItemId>,
    /// Items imported by an OS file drop, to place on the Timeline at the drop point this frame
    /// (in the coordinates of the viewport the files were dropped on).
    pending_timeline_drop: Option<(Vec<filmcraft_engine::project::ItemId>, egui::Pos2, egui::ViewportId)>,
    /// The edit the Clip Mismatch Warning asks about (command, parameters); it runs with
    /// `matchSequence` once answered.
    clip_mismatch: Option<(String, serde_json::Value)>,
    /// Files being dragged over a window from the OS (count, pointer, viewport): the Timeline previews where they would land.
    file_drag_hover: Option<(usize, egui::Pos2, egui::ViewportId)>,
    /// Files dropped on the dock's floating windows last frame; the dock area reports them after
    /// the panels have drawn, so they are imported next frame.
    window_files: Vec<craft_ui::runtime::drag::OsFile>,
    /// Files the native Timeline accepted in its own viewport. Import only in root input
    /// handling, before any dock body draws: an import can open a different project.
    native_timeline_drops: VecDeque<NativeTimelineDrop>,
    timeline_view_last: Option<filmcraft_engine::project::SequenceView>,
    pub fps: f32,
    last_time: f64,
    bindings: Vec<menus::KeyBinding>,
    /// Shortcut-set revision `bindings` were built from.
    bindings_rev: u64,
    /// The menu tree last sent to `hooks.menu_changed` (the native menu bar).
    menu_sent: Vec<menus::MenuItem>,
    /// Keyboard Shortcuts dialog state.
    pub shortcut_editor: panels::shortcuts_dialog::EditorState,
    pub tl: panels::timeline::TlState,
    /// The audio meters' levels per strip (au.A29).
    pub meters: std::collections::HashMap<u64, Vec<craft::audio::ui::meter::ChannelLevel>>,
    pub(crate) transcript_cache: panels::transcript_cache::TranscriptCache,
    /// Commands from outside the UI (native menu bar), invoked on the UI thread.
    pub command_inbox: Option<Receiver<String>>,
    /// A V key press (or a Ctrl+V paste) reached the app and its release hasn't yet.
    v_down: bool,
    /// OS files/image that were already on the clipboard when the last Copy/Cut ran. Paste ignores
    /// that same media so it pastes the copied clips instead (#697).
    pub(crate) stale_clipboard_media: Option<String>,
    /// GPU compositor (when running on wgpu): device state + compositor + the egui texture it feeds.
    pub gpu: Option<GpuState>,
    /// Preview render job being watched (job id, where to start playing when it completes).
    watched_render: Option<(u64, Tick)>,
    /// The status bar's running-job text as last shown.
    job_text: Option<panels::JobText>,
    /// Running jobs' texts in the export queue and the Progress panel as last shown.
    steady_texts: panels::SteadyTexts,
    /// Settings last applied to the UI (theme, tooltips, frame cache, audio device).
    applied_prefs: Option<filmcraft_engine::autosave::Preferences>,
    /// Settings ▸ Appearance ▸ UI Scale last applied, with the system scale it was applied for.
    applied_ui_scale: Option<(Option<f32>, f32)>,
    workspace_restored: bool,
    /// Window ▸ Workspaces: saved layouts ([`dock::WORKSPACES_FILE`] in the data directory).
    pub workspace_prefs: dock::WorkspacePrefs, // P3(shell-w12): sh.A8 (the old `workspaces`; its writer removes it with its readers)
    /// The app's workspaces (sh.A8): built with `.edits(WorkspaceEdits::UntilSaved)`.
    pub workspaces: craft_behavior::dock::WorkspaceSet<PanelKind>,
    /// Workspace names and the current one, as last handed to the native menu.
    menu_workspaces: (Vec<String>, String),
}

pub struct GpuState {
    pub render_state: eframe::egui_wgpu::RenderState,
    pub compositor: filmcraft_gpu::GpuCompositor,
    pub texture: Option<egui::TextureId>,
    pub last_key: Option<FrameKey>,
    pub size: (u32, u32),
    /// Composite time of the last frame (ms).
    pub last_ms: f32,
    /// Set by the device's uncaptured-error handler: the GPU path failed (validation, lost
    /// device, out of memory). The app then drops it and composites on the CPU.
    pub broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Largest texture side the device accepts.
    pub max_texture: u32,
}
