//! The FilmCraft egui frontend.
//!
//! Thin by design: all project changes go through `filmcraft_engine::Session::execute`; this crate
//! owns only presentation state ([`state::UiState`]), GPU textures, the playback clock and the
//! control-channel handlers. Swap it for another toolkit without touching the engine.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

/// FilmCraft as craft-update knows it, with its 128 px icon and accent colour: the update
/// prompt shows both, and an AppImage's menu entry gets the icon.
#[cfg(not(target_arch = "wasm32"))]
pub const UPDATE_APP: craft::update::app::App = craft::update::app::App {
    icon_png: Some(include_bytes!("../../../assets/app-icon/hicolor/128x128/apps/ai.storyteller.filmcraft.png")),
    accent: Some([0x8b, 0x5c, 0xf6]),
    ..craft::update::suite::FILMCRAFT
};

/// Raises the deliberate fault of `ui.debug.injectPanic` (`panic_next_frame`), which checks that the UI pass's
/// `catch_unwind` keeps the session: it unwinds with `what` as its payload, which the error window shows, without
/// going through the panic hook (it is no crash to log). Nothing else calls it.
pub(crate) fn injected_fault(what: &str) -> ! {
    std::panic::resume_unwind(Box::new(what.to_owned()))
}

/// A literal UI string in the language the interface is drawn in (`i18n::I18N`). Only literals: the
/// i18n tests read every `tl!` literal in the crate and require a Spanish translation for it.
macro_rules! tl {
    ($s:literal) => {
        $crate::i18n::I18N.t($crate::i18n::lang(), $s)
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
        craft::i18n::fmt(tl!($s), &[$((stringify!($k), ToString::to_string(&tlf!(@v $k $(= $v)?)).as_str())),*])
    };
}

#[cfg(not(target_arch = "wasm32"))]
pub mod agents;
pub mod appearance;
// Kept for readers not yet migrated: automation::Registry; remove when they migrate
pub mod automation;
pub mod control;
pub mod control_holds;
pub mod dock;
mod dock_ui;
mod drag;
pub mod exit_hook;
/// Thumbnail textures kept before the least recently used are freed (each is up to 320 px wide).
const MAX_THUMB_TEXTURES: usize = 512;

pub mod frames;
pub mod framework;
pub mod graphics_notice;
pub mod header;
pub mod i18n;
pub mod jobs;
pub mod links;
pub mod menu_model;
pub mod menus;
pub mod native_dialogs;
pub mod notices;
pub mod os_window;
pub mod panels;
pub mod perf;
#[cfg(not(target_arch = "wasm32"))]
pub mod play_ahead;
pub mod scope_worker;
pub mod scrub;
pub mod sequence_tabs;
mod shuttle;
pub mod source_playback;
pub mod state;
pub mod updates_ui;
mod value_edit;
pub mod widgets;

use std::collections::HashMap;
use std::sync::Arc;

use egui::{TextureHandle, TextureOptions};
use filmcraft_engine::{Services, Session};
use filmcraft_time::Tick;
use serde_json::{Value, json};

pub use control::ControlStatus;
pub use craft::automation::ControlRequest;
use dock::{LayoutExt as _, PanelKind};
use frames::{FrameKey, FrameServer, Target};
use state::UiState;

mod app;
mod audio;
mod gpu;
mod hooks;

use audio::shuttle_mix_rate;
pub use audio::{AUDIO_RETRY_S, AUDIO_STALL_S, playback_mix};
pub use gpu::gpu_compositor_unsupported;
pub use hooks::{AudioDevices, AudioOut};
// Kept for readers not yet migrated: HostHooks, ClipboardMedia, RelinkHint, SystemThemeFn; remove when they migrate
pub use hooks::{ClipboardMedia, HostHooks, RelinkHint, SystemThemeFn};

pub(crate) use native_dialogs::EXPORT_SAVE_DIALOGS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialog {
    About,
    NewSequence,
    /// Settings (Preferences window; page in `UiState::settings`).
    Preferences,
    /// "Recover unsaved changes from `<time>`?" (shown at startup when a dead session left some).
    // Kept for readers not yet migrated: Dialog::Recovery; remove when they migrate
    Recovery,
    /// "Are you sure you want to discard your changes?" (File ▸ Revert).
    // Kept for readers not yet migrated: Dialog::RevertConfirm; remove when they migrate
    RevertConfirm,
    /// Clip ▸ Audio Gain… (G).
    // Kept for readers not yet migrated: Dialog::AudioGain; remove when they migrate
    AudioGain,
    /// Sequence ▸ Delete Tracks….
    // Kept for readers not yet migrated: Dialog::DeleteTracks; remove when they migrate
    DeleteTracks,
    /// Sequence ▸ Add Tracks….
    // Kept for readers not yet migrated: Dialog::AddTracks; remove when they migrate
    AddTracks,
    /// Sequence ▸ Sequence Settings….
    // Kept for readers not yet migrated: Dialog::SequenceSettings; remove when they migrate
    SequenceSettings,
    /// Set Transition Duration (double-click a transition in the Timeline).
    // Kept for readers not yet migrated: Dialog::TransitionDuration; remove when they migrate
    TransitionDuration,
    /// Clip Mismatch Warning: the first clip put in an empty sequence doesn't match its settings
    /// (Settings ▸ Timeline ▸ Show Clip Mismatch Warning dialog; `panels::clip_mismatch`).
    // Kept for readers not yet migrated: Dialog::ClipMismatch; remove when they migrate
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
    /// The stop under way is playback's own (its end or a stop point), not a press: the frame
    /// (`cumulative_frame_nr`) it happens in.
    stopping_by_itself: Option<u64>,
    /// The frame of the stop a live switching pass is held open at (`panels::multicam::on_stop`).
    held_since: Option<u64>,
    /// Where a stop by itself rests on the end of its range rather than on the last frame played (a
    /// postroll's end): a pass held there cuts on the frame before, and ends here.
    pub(crate) stop_end: Option<Tick>,
    /// The end a held live switching pass ends at, when it is not the time it is held at.
    pub(crate) held_end: Option<Tick>,
}

/// Why the control server is not serving although `--control` was given, for the status bar
/// (#3436). The UI translates each cause as a whole sentence; the desktop app maps its
/// `control_server::DisabledWhy` onto this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlNotice {
    /// `FILMCRAFT_CONTROL_TOKEN` is missing or malformed.
    Token,
    /// The port could not be bound — usually another program is already listening on it (#3313).
    Bind { port: u16, error: String },
}

/// A relink pick's command, params and the document/dialog that opened it.
#[derive(Clone, Debug, PartialEq)]
pub struct RelinkPickHint {
    pub command: String,
    pub params: serde_json::Value,
    /// The Link Media dialog instance that opened the pick, if any.
    pub dialog: Option<craft::ui::dialog::DialogId>,
    /// The document epoch the pick was opened in.
    pub epoch: u64,
}

/// What a browser file's handle answers in [`FilmcraftApp::take_pending_import`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportPick {
    /// No picker asked for this file: it is a genuine dropped file.
    Dropped,
    /// File ▸ Import picked it for this bin in this document.
    Picked { bin: filmcraft_project::BinId, epoch: u64 },
    /// A picker asked for it in another document; discard it and do not open or import it.
    Stale,
}

pub struct FilmcraftApp {
    pub session: Session,
    /// Help's practice script and its private example monitor while Lined Script shows Help (#5364).
    pub(crate) script_practice: Option<panels::script::Practice>,
    /// Commands the framework fired in the last frame, moved in by `framework::before_input` and
    /// drained once per frame by `handle_shortcuts`.
    pub(crate) fired: Vec<craft::ui::runtime::commands::Fired>,
    /// Whether the input of the last two frames (the older first) held a Cut clipboard event with no Delete key press:
    /// Windows' Shift+Delete, which the framework reads as the chord's press (`keys::is_cut_chord`).
    pub(crate) cut_chords: [bool; 2],
    /// The undo mark of each running value gesture, forgotten when it ends.
    pub(crate) edit_marks: HashMap<craft::behavior::GestureId, filmcraft_engine::UndoMark>,
    /// Selection follows ordinary keyframe moves through the session's undo history.
    pub(crate) key_moves: panels::effect_controls::keys::KeyMoves,
    /// Each running drag of a clip's Volume line between two keyframes: the level (dB) under the
    /// pointer when it began, and the media time and level of the two keyframes then.
    pub(crate) line_grabs: HashMap<craft::behavior::GestureId, (f64, Vec<(filmcraft_time::Tick, f64)>)>,
    /// The running Shift drag of a Volume line, which moves every selected audio clip's level.
    pub(crate) volumes_drag: Option<panels::timeline_volume::VolumesDrag>,
    /// The mask corners as the running roundness drag shows them: the mask is rounded once, on
    /// release, so the widget is bound to its own live radius until then.
    pub(crate) corner_drag: Option<Vec<craft::draw::ui::corner::CornerTarget>>,
    /// What a capture holds in place of the live values.
    pub holds: control_holds::CaptureHolds,
    /// The relink command and its params of a web Locate pick while it is open; never saved.
    pub(crate) pending_relink: Option<RelinkPickHint>,
    /// The relink of a web Locate pick that was answered, with the handle key of the file that answered it: only that
    /// file relinks on its way through the intake, so a drop meanwhile still imports; never saved.
    pub(crate) relink_pick: Option<(u64, RelinkPickHint)>,
    /// Provisional relink paths left by a closing Link Media dialog, settled on the current project by the next pass.
    pub(crate) relink_settle: Arc<std::sync::Mutex<Vec<(String, u64)>>>,
    /// The browser files File ▸ Import picked on their way through the intake (by handle key), with
    /// the bin each goes into and the document epoch that asked for it: they are imported into that
    /// document only, a project into the current one, where a dropped file in the same or another
    /// batch opens; never saved.
    pub(crate) pending_import: Vec<(u64, filmcraft_project::BinId, u64)>,
    /// While no project is open, the document epoch of the empty project the session holds in its place (at launch on
    /// Home, and after Close Project). New, Open, the demo or adding media to it opens a project. See
    /// [`FilmcraftApp::project_open`].
    pub(crate) no_project: Option<u64>,
    /// Whether the startup recovery offer is still to be shown.
    pub(crate) offer_recovery: bool,
    /// The control channel the automation interface serves.
    pub(crate) control: Option<craft::automation::ControlChannel>,
    /// The `ui.resize` requests waiting for the window to present a frame at their size.
    pub(crate) resizes: Vec<app::control::ResizeWait>,
    /// The running `ui.drag`, advanced one step at a time in the control step so it can
    /// follow a pointer hold; later requests wait for it.
    pub(crate) control_drag: Option<control::ControlDrag>,
    /// A `ui.drag` step was withdrawn and the drag has ended: its held reply gets
    /// the input-cancelled error at the pass's end, not success.
    pub(crate) control_drag_withdrawn: bool,
    /// The running control server; dropping it stops the server, so the app holds it beside `control`.
    #[allow(dead_code)] // held for its drop
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) control_listener: Option<craft::automation::server::Listening>,
    /// The file panels the app's frame pumps on the main window's dialog host each pass; the app is their one owner.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) file_panels: Option<craft::dialogs::service::FilePanels>,
    /// The menu bar the framework draws, rebuilt when the commands change.
    pub(crate) menu_bar: craft::ui::contract::Tracked<craft::menu::MenuBar>,
    /// The native menu on platforms that have one.
    pub native_menu: Option<craft::menu::NativeMenu>,
    /// The intake of OS open requests, set by the web `start` (`None` by default).
    pub(crate) intake: Option<craft::platform::open::IntakeSender>,
    /// What the OS asks of the desktop app from outside (macOS: files opened from Finder, the Dock's Quit), read every
    /// logic pass.
    pub(crate) os_requests: Option<std::rc::Rc<craft::platform::open::FileIntake>>,
    /// The files of each request to open some, waiting for the save prompt's answer.
    pub(crate) os_files: std::collections::VecDeque<Vec<std::path::PathBuf>>,
    /// While a pass imports the files the OS asked to open: each caption file those imports read and its
    /// warnings, listed once the pass is done (`panels::caption_import::collect_documents`).
    pub(crate) caption_import_drain: Option<Vec<(String, Vec<String>)>>,
    /// The last frame of a Quit the OS asked for: the one its close request arrives in.
    pub(crate) quit_frame: Option<u64>,
    /// Where the app colour editor gets its system panel from.
    pub color_panel: widgets::color_picker::ColorPanelSource,
    /// The one app-held system colour panel the app colour editor lends to its picker.
    pub color_panel_slot: Option<craft::color_ui::SystemPanel>,
    /// Which hosted colour editor the app-held panel serves (`color_picker::poll_hosted`).
    pub(crate) hosted_color_panel: widgets::color_picker::HostedPanel,
    /// The open Save changes prompt.
    pub(crate) save_prompt: Option<panels::save_prompts::SavePrompt>,
    /// The open Delete Redoable prompt.
    pub(crate) history_prompt: Option<craft::ui::dialog::DialogId>,
    /// The open hosted forms.
    pub(crate) forms: panels::command_forms::OpenForms,
    /// The mask pen in progress.
    pub(crate) mask_pen: Option<panels::masks::MaskPen>,
    /// The second press of a double click on the Program picture, while the transform box that the first click let go
    /// of holds it.
    pub(crate) second_press: Option<panels::transform_handles::SecondPress>,
    /// The armed eyedropper.
    pub(crate) eyedropper: panels::eyedropper::EyedropperSession,
    /// The graphics tools' state.
    pub(crate) graphics_tools: panels::graphics::GraphicsTools,
    /// The suite's theme store.
    pub(crate) theme: craft::theme_store::SuiteClient,
    /// The command catalog last handed to the runtime and its `menus::catalog_generation`: rebuilt only when that moves.
    pub(crate) catalog_cache: Option<(u64, craft::ui::runtime::commands::AppCatalog)>,
    /// The app-scope command states handed to the runtime; rewritten only when they differ, so the
    /// runtime sees one revision while nothing changes.
    pub(crate) command_states: craft::ui::contract::Tracked<craft::ui::runtime::commands::CommandStates>,
    pub(crate) template_watch: craft::platform::watch::FileWatch<()>,
    pub ui: UiState,
    // Kept for readers not yet migrated: app.hooks; remove when they migrate
    pub hooks: HostHooks,
    // Kept for readers not yet migrated: app.auto; remove when they migrate
    pub auto: automation::Registry,
    pub frames: Arc<FrameServer>,
    /// Video Scopes signals and images, computed off the UI pass.
    pub scope_worker: scope_worker::ScopeWorker,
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
    pub dialog: Option<Dialog>,
    pub(crate) system_info: Option<panels::info_dialogs::SystemInfo>,
    pub(crate) updates_rt: updates_ui::Runtime,
    /// The native file dialog the host is showing ([`Self::pick`]).
    native_dialog: Option<native_dialogs::PendingDialog>,
    /// Commands whose media was still loading, run again each frame ([`Self::execute_when_loaded`]).
    loading_retries: Vec<app::loading_retry::LoadingRetry>,
    /// The next identifier a queued loading request gets, and which request owns the current status.
    next_loading_id: u64,
    status_owner: Option<u64>,
    /// Named textures (monitors, thumbnails) with the key they show.
    textures: HashMap<String, (FrameKey, Option<u64>, bool, TextureHandle)>,
    /// The UI pass each thumbnail texture was last used in: thumbnails beyond
    /// [`MAX_THUMB_TEXTURES`] are freed, least recently used first (#1682).
    thumb_used: HashMap<String, u64>,
    /// Why the control server is not serving although `--control` was given (a malformed
    /// `FILMCRAFT_CONTROL_TOKEN`, a port that cannot be bound): shown whenever the status bar is
    /// idle (#3436). It is also in `filmcraft.log`; `None` when the server is running.
    pub(crate) control_notice: Option<ControlNotice>,
    /// How the `--control` listener came up (set by the host): `ui.inspect` reports it under
    /// `control`, so a port that failed to bind is visible to agents, not just stderr (#3313).
    pub control_status: Option<ControlStatus>,
    /// Agents in the open window through the ArtCraft Launcher's switch (set by the host).
    #[cfg(not(target_arch = "wasm32"))]
    pub agents: agents::Agents,
    /// The workspace the dock area shows: `ui.dock` stays the saved source of truth, and this
    /// follows it (`dock_ui::sync_live`). One `Arc` across frames, so an idle pass reads no spec.
    pub(crate) dock_live: Arc<dock::Workspace>,
    /// The panels' specs the dock area reads (titles, window kinds).
    pub(crate) dock_specs: craft::ui::contract::Tracked<dock_ui::FilmSpecs>,
    /// The OS windows the floating windows showed in last pass, by a panel of each.
    pub(crate) dock_windows: Vec<(PanelKind, egui::ViewportId)>,
    pub(crate) dock_id: Option<egui::Id>,
    /// Where the dock area floated panels last pass, for docking commands run outside it.
    pub(crate) dock_float_space: Option<craft::ui::docking::FloatSpace<PanelKind>>,
    /// The panel the app asked to take key focus since the last dock pass (`ui.set {focused}`, a
    /// cue that moves into Source's group): the next pass asks the dock area to focus it once.
    pub(crate) dock_focus: Option<PanelKind>,
    /// The panel this pass asks the dock area to focus: `dock_focus` as the pass began. The
    /// request belongs to the whole pass, and the shell can run its body more than once in a pass
    /// (a measuring run before the real one), so every run passes it.
    pub(crate) dock_focus_pass: Option<PanelKind>,
    /// The floating panel the app brought forward since the last dock pass (the last applied
    /// Activate): the next pass asks the dock area to raise its window once. Key focus stays where
    /// it was, as production's raised window put no focus on a control.
    pub(crate) dock_raise: Option<PanelKind>,
    /// The panel this pass asks the dock area to raise: `dock_raise` as the pass began, for every
    /// run of the pass, as `dock_focus_pass`.
    pub(crate) dock_raise_pass: Option<PanelKind>,
    /// The panel whose group held key focus after the last dock pass (`DockOutput::focused`): a
    /// change of it (an access click or the keyboard moving focus into another group) focuses
    /// that panel, as a press in its body does.
    pub(crate) dock_key_focus: Option<PanelKind>,
    /// Whether the current or the previous frame's first pass had input events: a key focus move in a
    /// later pass, or in the frame after an access click, came from that input.
    pub(crate) dock_frame_input: bool,
    /// Whether the previous frame's first pass had input events.
    pub(crate) dock_last_frame_input: bool,
    /// The frame whose forwarded floating-window keys were last replayed: a later pass or
    /// repeated body run of that frame forwards the same batch again, and it must fire once.
    pub(crate) dock_forwarded_keys_frame: Option<u64>,
    /// Explicit automation mode: native widget input and native menu commands are excluded.
    pub(crate) control_input_only: bool,
    /// Set while a control-channel `engine.execute` runs: a command whose menu form opens a
    /// dialog to ask for parameters runs the engine command instead (an agent cannot see or
    /// close a dialog; `ui.menu.invoke` keeps the menu behaviour, #1540).
    pub(crate) engine_call: bool,
    /// Backend focus of the root window, as the raw input of the frame reported it.
    pub(crate) native_window_focused: Option<bool>,
    /// This frame's UI pass got control (injected) input: what it clicks or types is an agent's or a
    /// script's, not the person's (Settings › AI Integrations refuses to save it).
    pub(crate) synthetic_pass: bool,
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
    /// BS.1770 loudness of the programme as it plays, and the next sample position to feed.
    pub(crate) loudness: Option<(filmcraft_audio_dsp::LoudnessMeter, i64)>,
    /// Status message last shown and when it first appeared (messages expire after a few seconds).
    status_seen: (String, f64),
    /// A paused monitor drew a stand-in (nearest cached) picture last frame: its exact frame is
    /// still decoding.
    pub(crate) monitor_inexact: bool,
    /// Per monitor: the frames it asked for on its latest paused passes, oldest first (stand-ins
    /// while the newest renders, see `panels::monitor`).
    pub(crate) monitor_asked: HashMap<String, std::collections::VecDeque<FrameKey>>,
    /// The frame whose picture the Program monitor drew last: the frame due, or its stand-in.
    pub(crate) program_shown: Option<FrameKey>,
    /// Program requested a GPU sequence plan in this dock pass, even if it is still pending.
    pub(crate) program_plan_requested: Option<i64>,
    /// A panic in the UI pass, shown in an error window until dismissed.
    pub ui_error: Option<String>,
    /// The window runs in a fallback graphics mode (set by the desktop host): a notice with a
    /// button back to the default mode (see [`graphics_notice`]).
    pub graphics_notice: Option<graphics_notice::GraphicsNotice>,
    /// A plain notice the host posts (Nightly session health), shown above the status bar
    /// until dismissed (see [`notices`]). Not a modal: a Launcher start has nobody to dismiss one.
    pub notice: Option<notices::Notice>,
    /// The card that tells the keys taken out of the saved shortcut sets, while one is posted (see
    /// [`panels::shortcuts`]), with how many of the pending keys it names.
    pub(crate) shortcuts_notice: Option<(craft::ui::runtime::toast::ToastId, usize)>,
    /// Fault injection for robustness tests: the next UI pass panics.
    #[doc(hidden)]
    pub panic_next_frame: bool,
    /// The next close request quits without asking to save (Save / Don't Save was chosen in the
    /// quit prompt, or the control channel's `app.quit`).
    pub quit_confirmed: bool,
    fonts_ready: bool,
    /// Where every language change installs the interface fonts from.
    font_source: appearance::FontSource,
    /// The web font the host is fetching for a language choice, if any (see `apply_language`).
    pending_web_font: Option<i18n::WebFontRequest>,
    /// The id of the latest web font request; a late answer to an older request is ignored.
    web_font_request_id: u64,
    /// The sequence whose view `ui.timeline` holds, and that view as it was last exchanged with
    /// `session.state.timeline_views` (see `sync_timeline_view`).
    timeline_view_of: Option<filmcraft_engine::project::ItemId>,
    /// Files dropped on the dock's floating windows last frame; the dock area reports them after
    /// the panels have drawn, so they are imported next frame.
    window_files: Vec<craft::ui::runtime::drag::OsFile>,
    timeline_view_last: Option<filmcraft_engine::project::SequenceView>,
    /// The Timeline's setup as it was last read from or written to its file (see `keep_timeline_setup`); `None` before it
    /// is read.
    timeline_setup: Option<state::TimelineSetup>,
    /// That write failed. It is tried again at the next change and when the app closes, not in every frame.
    timeline_setup_unsaved: bool,
    pub fps: f32,
    last_time: f64,
    pub tl: panels::timeline::TlState,
    /// The audio meters' levels per strip.
    pub meters: std::collections::HashMap<u64, Vec<craft::audio::ui::meter::ChannelLevel>>,
    /// Text ▸ Search: the project-wide transcript search running for the current query.
    pub(crate) media_search: panels::text::search::Search,
    pub(crate) transcript_cache: panels::transcript_cache::TranscriptCache,
    /// GPU compositor (when running on wgpu): device state + compositor + the egui texture it feeds.
    pub gpu: Option<GpuState>,
    /// Preview render job being watched (job id, where to start playing when it completes).
    watched_render: Option<(u64, Tick)>,
    /// Running jobs' texts in the export queue and the Progress panel as last shown.
    steady_texts: panels::SteadyTexts,
    /// Settings last applied to the UI (theme, tooltips, frame cache, audio device).
    applied_prefs: Option<filmcraft_engine::autosave::Preferences>,
    /// A Hindi preference write failed after changing the in-memory value. Consumed on application.
    hindi_pref_save_error: Option<String>,
    /// Settings ▸ Appearance ▸ UI Scale last applied, with the system scale it was applied for.
    applied_ui_scale: Option<(Option<f32>, f32)>,
    workspace_restored: bool,
    /// The layout `workspaces.json` remembered (`last`) when the workspace in use it names is none (an edited or
    /// damaged file): no workspace's edit, so it is written back as it was while no workspace is current.
    pub(crate) unrestored_layout: Option<dock::SavedWorkspace>,
    /// The app's workspaces: built with `.edits(WorkspaceEdits::UntilSaved)`.
    pub workspaces: craft::behavior::dock::WorkspaceSet<PanelKind>,
}

pub struct GpuState {
    scopes: app::gpu_scopes::LiveScopes,
    /// The compositor's display-encoded output, held alongside its UI registration.
    presented_view: Option<eframe::wgpu::TextureView>,
    presented_epoch: u64,
    pub render_state: eframe::egui_wgpu::RenderState,
    pub compositor: filmcraft_gpu::GpuCompositor,
    pub texture: Option<egui::TextureId>,
    pub last_key: Option<FrameKey>,
    pub last_generation: Option<u64>,
    pub size: (u32, u32),
    /// Composite time of the last frame (ms).
    pub last_ms: f32,
    /// Set by the device's uncaptured-error handler: the GPU path failed (validation, lost
    /// device, out of memory). The app then drops it and composites on the CPU.
    pub broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Largest texture side the device accepts.
    pub max_texture: u32,
    pub resident_nv12: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}
