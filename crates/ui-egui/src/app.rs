use std::sync::mpsc::Receiver;

use super::audio::{AUDIO_RETRY_S, AUDIO_STALL_S};
use super::gpu::{gpu_compositor_unsupported, plan_side};
use super::*;

pub(crate) mod control;
mod files;
mod frame;
mod gpu;
pub(crate) mod gpu_scopes;
mod input;
mod keys;
mod playback;
mod prefs;
mod textures;
mod window;

impl FilmcraftApp {
    /// Build the app around one shared `FrameServer`, falling back to the default language on an unparsable preference and loading workspaces from the prefs
    /// directory. The theme store opens from the copy of the suite choice the preferences saved.
    pub fn new(session: Session, ctx: &egui::Context) -> Self {
        let frames = Arc::new(FrameServer::new(session.media.clone(), session.services.clone(), session.previews.clone(), FrameServer::default_workers()));
        Self::with_frames(session, frames, ctx)
    }

    /// The app around `frames`, a frame server it shares: Help's private Source monitor shares the window's.
    pub(crate) fn with_frames(mut session: Session, frames: Arc<FrameServer>, ctx: &egui::Context) -> Self {
        session.shortcuts.register_external(menus::external_commands());
        session.shortcuts.register_fixed(crate::framework::fixed_overrides());
        let offer_recovery = !session.recovery_candidates().is_empty();
        let workspace_prefs =
            session.prefs_path.as_ref().and_then(|p| p.parent()).map(|d| dock::WorkspacePrefs::load(&d.join(dock::WORKSPACES_FILE))).unwrap_or_default();
        let remembered_layout = workspace_prefs.last.clone();
        let workspaces = workspace_prefs
            .into_set(&dock::builtin_set())
            .edits(craft::behavior::dock::WorkspaceEdits::UntilSaved)
            .order(craft::behavior::dock::WorkspaceOrder::ByName)
            .deletes(craft::behavior::dock::WorkspaceDeletes::Current);
        // a layout remembered for a workspace in use that names none is no edit of the set; it stays as written
        let unrestored_layout = remembered_layout.filter(|_| workspaces.current().is_none());
        // The code of the saved language (`system` resolved); `i18n::apply_language` installs its fonts, and
        // falls back to English when none cover it, on the first logic pass.
        let language = i18n::code(i18n::pref_lang(&session.prefs.general.interface_language, &HostHooks::default())).to_owned();
        // A session whose preferences are not persisted (tests, a run with no data folder) keeps its theme
        // selection to itself rather than sharing the suite folder with every suite app on the machine.
        let theme = appearance::open_store(&session.prefs.appearance.last_suite, ctx, session.prefs_path.is_none());
        Self {
            session,
            script_practice: None,
            fired: Vec::new(),
            cut_chords: [false; 2],
            edit_marks: Default::default(),
            key_moves: Default::default(),
            line_grabs: Default::default(),
            volumes_drag: None,
            corner_drag: None,
            holds: Default::default(),
            pending_relink: None,
            relink_pick: None,
            pending_import: Vec::new(),
            no_project: None,
            offer_recovery,
            control: None,
            resizes: Vec::new(),
            control_drag: None,
            control_drag_withdrawn: false,
            #[cfg(not(target_arch = "wasm32"))]
            control_listener: None,
            #[cfg(not(target_arch = "wasm32"))]
            file_panels: None,
            menu_bar: Default::default(),
            native_menu: None,
            intake: None,
            os_requests: None,
            os_files: Default::default(),
            quit_frame: None,
            color_panel: Default::default(),
            color_panel_slot: None,
            hosted_color_panel: Default::default(),
            save_prompt: None,
            history_prompt: None,
            forms: Default::default(),
            mask_pen: None,
            eyedropper: Default::default(),
            graphics_tools: Default::default(),
            theme,
            catalog_cache: None,
            command_states: craft::ui::contract::Tracked::new(Default::default()),
            template_watch: craft::platform::watch::FileWatch::new(craft::host::Wake::new({
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            })),
            ui: UiState { language, ..UiState::default() },
            // Kept for the readers listed at these fields in `FilmcraftApp`; remove when they migrate
            hooks: HostHooks::default(),
            auto: Default::default(),
            frames,
            scope_worker: scope_worker::ScopeWorker::new(),
            playback: Playback { speed: 1.0, ..Default::default() },
            source_playback: Default::default(),
            audio: None,
            scrub_out: None,
            scrub_rate: None,
            scrub_sequence: None,
            scrub: Default::default(),
            dialog: None,
            system_info: None,
            updates_rt: Default::default(),
            native_dialog: None,
            textures: HashMap::new(),
            thumb_used: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            agents: Default::default(),
            control_notice: None,
            control_status: None,
            dock_live: Arc::new(dock::Workspace::new(dock::Layout::default())),
            dock_specs: craft::ui::contract::Tracked::new(dock_ui::FilmSpecs::default()),
            dock_windows: Vec::new(),
            dock_id: None,
            dock_float_space: None,
            dock_focus: None,
            dock_focus_pass: None,
            dock_raise: None,
            dock_raise_pass: None,
            dock_key_focus: None,
            dock_frame_input: false,
            dock_last_frame_input: false,
            dock_forwarded_keys_frame: None,
            control_input_only: false,
            engine_call: false,
            native_window_focused: None,
            synthetic_pass: false,
            clock_start: web_time::Instant::now(),
            ui_clock: 0.0,
            ui_clock_offset: None,
            #[cfg(test)]
            test_now: None,
            loudness: None,
            status_seen: (String::new(), 0.0),
            monitor_inexact: false,
            monitor_asked: HashMap::new(),
            program_shown: None,
            program_plan_requested: None,
            ui_error: None,
            graphics_notice: None,
            notice: None,
            shortcuts_notice: None,
            panic_next_frame: false,
            quit_confirmed: false,
            fonts_ready: false,
            font_source: appearance::FontSource::default(),
            pending_web_font: None,
            web_font_request_id: 0,
            timeline_view_of: None,
            timeline2_view_of: None,
            window_files: Vec::new(),
            timeline_view_last: None,
            timeline2_view_last: None,
            last_active_sequence_seen: None,
            timeline_setup: None,
            timeline_setup_unsaved: false,
            fps: 60.0,
            last_time: 0.0,
            tl: Default::default(),
            tl2: Default::default(),
            cross_drag: None,
            cross_move_source: None,
            tab_split_drag: None,
            meters: Default::default(),
            media_search: Default::default(),
            transcript_cache: Default::default(),
            gpu: None,
            watched_render: None,
            steady_texts: Default::default(),
            applied_prefs: None,
            hindi_pref_save_error: None,
            applied_ui_scale: None,
            workspace_restored: false,
            unrestored_layout,
            workspaces,
        }
    }

    /// Shows Home with no project open: the session's project is the empty one it holds in a project's place until New
    /// Project, Open, the demo or media added to it opens one.
    pub fn show_home_without_project(&mut self) {
        self.no_project = Some(self.session.document_epoch);
        self.ui.mode = state::Mode::Home;
    }

    /// Whether a project is open: false while the session holds only the empty project of the launch screen or of a
    /// closed project, unchanged. Any change to it (media, a bin, a sequence) makes it a project.
    pub fn project_open(&self) -> bool {
        self.no_project.is_none_or(|epoch| {
            epoch != self.session.document_epoch || !self.session.project.items.is_empty() || self.session.is_dirty() || self.session.path.is_some()
        })
    }

    /// Whether a background job (an export, a render, a media job) is still running.
    pub(crate) fn background_job_running(&self) -> bool {
        self.session.jobs.iter().any(|job| !job.progress.finished.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Notes a project that opened since the last pass while none was open, however it opened (a Home card, a menu,
    /// a dropped file, the automation interface): from Home, the editor shows it.
    pub(crate) fn settle_project_open(&mut self) {
        if self.no_project.is_some() && self.project_open() {
            self.no_project = None;
            if self.ui.mode == state::Mode::Home {
                self.ui.mode = state::Mode::Edit;
            }
        }
    }

    /// The relink command and params of the relink pick that is open, waiting for its answer.
    pub fn pending_relink(&self) -> Option<&(String, serde_json::Value)> {
        self.pending_relink.as_ref()
    }

    /// The relink command and params of the web Locate pick that the browser file with handle `key` answered (taken
    /// once); `None` for any other file, such as one dropped while the pick was open.
    pub fn take_relink_pick(&mut self, key: u64) -> Option<(String, serde_json::Value)> {
        let (_, command, params) = self.relink_pick.take_if(|(picked, _, _)| *picked == key)?;
        Some((command, params))
    }

    /// The bin File ▸ Import's picker asked for when the browser file with handle `key` came from it (taken once);
    /// `None` for a dropped file.
    pub fn take_pending_import(&mut self, key: u64) -> Option<filmcraft_project::BinId> {
        let at = self.pending_import.iter().position(|(picked, _)| *picked == key)?;
        Some(self.pending_import.remove(at).1)
    }

    /// Install the interface fonts from `source` instead of this build's and system's faces.
    pub fn with_font_source(mut self, source: appearance::FontSource) -> Self {
        self.font_source = source;
        self
    }

    /// Completes the web font request `id` that `apply_language` made, with the bytes the host
    /// fetched or the failure. The current request installs the font and applies its language; a
    /// request a later choice superseded is ignored. A font that fails the check leaves the
    /// language as it was and says so in the status line; choosing the language again retries.
    pub fn complete_web_font(&mut self, ctx: &egui::Context, id: u64, fetched: Result<Vec<u8>, String>) {
        let Some(pending) = self.pending_web_font.take_if(|p| p.id == id) else { return };
        match fetched.and_then(|bytes| self.font_source.set_web_chinese(bytes)) {
            Ok(()) => i18n::apply_language(self, ctx, &pending.code),
            Err(_) => self.ui.status = tl!("Could not load the language font. Please try again.").into(),
        }
        ctx.request_repaint();
    }

    /// Forward browser picks and drops to the window's file intake.
    pub fn with_intake(mut self, sender: craft::platform::open::IntakeSender) -> Self {
        self.intake = Some(sender);
        self
    }

    /// Act on what the OS asks of the app from outside: files to open and Quit.
    pub fn with_os_requests(mut self, intake: std::rc::Rc<craft::platform::open::FileIntake>) -> Self {
        self.os_requests = Some(intake);
        self
    }

    /// Serve the automation interface from `rx`.
    pub fn with_control(mut self, rx: Receiver<craft::automation::ControlRequest>) -> Self {
        self.control = Some(craft::automation::ControlChannel::new(rx));
        self
    }

    /// Keep the control server running for as long as the app lives.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_control_listener(mut self, listening: craft::automation::server::Listening) -> Self {
        self.control_listener = Some(listening);
        self
    }

    /// The file panels the frame pumps with the main window as their parent.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_file_panels(mut self, panels: craft::dialogs::service::FilePanels) -> Self {
        self.file_panels = Some(panels);
        self
    }

    /// Whether the startup recovery offer is shown (`--no-recover` turns it off).
    pub fn with_offer_recovery(mut self, offer: bool) -> Self {
        self.offer_recovery = offer;
        self
    }

    /// Isolate an automation-owned app from native keyboard, pointer, drop and menu input.
    /// Window close/quit and screenshot delivery remain available.
    pub fn with_control_input_only(mut self, rx: Receiver<craft::automation::ControlRequest>) -> Self {
        self.control_input_only = true;
        self.with_control(rx)
    }

    /// `--control` was given but the control server is not serving: keep the reason available to
    /// the status bar (drawn whenever it is idle), where a user or an agent can see it (#3436).
    pub fn with_control_notice(mut self, notice: crate::ControlNotice) -> Self {
        self.control_notice = Some(notice);
        self
    }

    pub fn services(&self) -> Arc<dyn Services> {
        self.session.services.clone()
    }

    /// Time used by logic-only ticks, playback and deadlines.
    ///
    /// The host clock is authoritative (egui's `InputState::time` is stale during
    /// `Context::run_logic`), but an egui pass's reported time can be ahead of it: deterministic
    /// harnesses step a simulated clock without sleeping. Taking the later value keeps those
    /// runs deterministic while a hidden tick still moves on the monotonic host clock.
    pub(crate) fn now(&self) -> f64 {
        #[cfg(test)]
        if let Some(now) = self.test_now {
            return now;
        }
        let host = self.clock_start.elapsed().as_secs_f64();
        let host = self.ui_clock_offset.map_or(host, |offset| host + offset);
        host.max(self.ui_clock)
    }

    /// Override `now()` with a deterministic value for tests; compiled only under `cfg(test)`.
    #[cfg(test)]
    pub(crate) fn set_now_for_test(&mut self, now: f64) {
        self.test_now = Some(now);
    }

    /// Rebuild the frame server if the session's media pool was replaced (e.g. project opened).
    fn sync_pool(&mut self) {
        if !Arc::ptr_eq(&self.frames.pool, &self.session.media) || !Arc::ptr_eq(&self.frames.previews, &self.session.previews) {
            self.frames = Arc::new(FrameServer::new(
                self.session.media.clone(),
                self.session.services.clone(),
                self.session.previews.clone(),
                FrameServer::default_workers(),
            ));
            // a new server starts with raw 16-bit planes off: keep what the live compositor takes
            self.frames.set_raw_16bit(self.gpu.as_ref().is_some_and(|g| g.compositor.uploads_raw_16bit()));
            self.textures.clear();
            self.thumb_used.clear();
            self.tl.reset_media_caches();
            self.tl2.reset_media_caches();
            self.ui.timeline1_sequence = None;
            self.ui.timeline2_sequence = None;
            self.ui.sequence_selections.clear();
            self.cross_drag = None;
            self.cross_move_source = None;
            self.tab_split_drag = None;
            self.last_active_sequence_seen = self.session.state.active_sequence;
            // the new frame server needs the Memory settings
            self.applied_prefs = None;
        }
    }

    pub fn status(&mut self, s: impl Into<String>) {
        self.ui.status = s.into();
    }

    /// Sequence shown in `pane` (`Timeline` or `Timeline2`). In single-timeline mode (`Timeline2`
    /// not open), `Timeline` always follows `session.state.active_sequence`.
    pub fn timeline_pane_sequence(&self, pane: PanelKind) -> Option<filmcraft_project::ItemId> {
        let valid = |raw: Option<u64>| raw.map(filmcraft_project::ItemId).filter(|id| self.session.project.sequence(*id).is_some());
        match pane {
            PanelKind::Timeline2 => valid(self.ui.timeline2_sequence).or_else(|| {
                let first = valid(self.ui.timeline1_sequence).or(self.session.state.active_sequence);
                self.session
                    .state
                    .open_sequences
                    .iter()
                    .copied()
                    .find(|id| Some(*id) != first && self.session.project.sequence(*id).is_some())
                    .or_else(|| self.session.project.sequences().map(|i| i.id).find(|id| Some(*id) != first))
                    .or(first)
            }),
            _ => {
                if self.ui.dock.is_visible(PanelKind::Timeline2) {
                    valid(self.ui.timeline1_sequence).or(self.session.state.active_sequence)
                } else {
                    self.session.state.active_sequence
                }
            }
        }
    }

    /// Route focus, Program monitor, active sequence, and per-sequence selection to `pane`
    /// (`Timeline` or `Timeline2`), optionally switching `pane` to `switch_seq`.
    pub fn focus_timeline_pane(&mut self, pane: PanelKind, switch_seq: Option<filmcraft_project::ItemId>) {
        if !pane.is_timeline() {
            self.ui.focused = pane;
            return;
        }
        let prev_active = self.session.state.active_sequence;
        // Preserve the current primary sequence pin before focusing Timeline2 for the first time.
        if pane == PanelKind::Timeline2 && self.ui.timeline1_sequence.is_none() {
            self.ui.timeline1_sequence = prev_active.map(|i| i.0);
        }
        if let Some(prev) = prev_active {
            self.ui.sequence_selections.insert(prev.0, self.session.state.selection.iter().map(|c| c.0).collect());
        }
        let target = switch_seq.filter(|id| self.session.project.sequence(*id).is_some()).or_else(|| self.timeline_pane_sequence(pane));
        match pane {
            PanelKind::Timeline => {
                if let Some(id) = target {
                    self.ui.timeline1_sequence = Some(id.0);
                }
            }
            PanelKind::Timeline2 => {
                if let Some(id) = target {
                    self.ui.timeline2_sequence = Some(id.0);
                }
            }
            _ => {}
        }
        self.ui.focused = pane;
        self.ui.last_timeline = pane;
        if let Some(target) = target
            && self.session.state.active_sequence != Some(target)
        {
            if self.playback.playing {
                self.stop();
            }
            // Commit any in-progress dynamic trim before clearing edit points on the old sequence.
            let _ = filmcraft_engine::trim::commit(&mut self.session);
            if !self.session.state.open_sequences.contains(&target) {
                self.session.state.open_sequences.push(target);
            }
            self.session.state.active_sequence = Some(target);
            let restored: Vec<filmcraft_project::ClipId> = self
                .ui
                .sequence_selections
                .get(&target.0)
                .map(|ids| {
                    ids.iter()
                        .copied()
                        .map(filmcraft_project::ClipId)
                        .filter(|cid| self.session.project.sequence(target).is_some_and(|q| q.find_item(*cid).is_some()))
                        .collect()
                })
                .unwrap_or_default();
            self.session.state.selection = restored;
            self.session.state.transition_selection.clear();
            self.session.state.caption_selection.clear();
            self.session.state.gap_selection = None;
            self.session.state.edit_points.clear();
        }
        self.last_active_sequence_seen = self.session.state.active_sequence;
        self.raise_program_for_timeline();
    }
}

impl FilmcraftApp {
    /// Applies the saved interface language once: `apply_language` installs its fonts and falls
    /// back to English when none cover it. The UI pass waits for it.
    fn logic_theme(&mut self, ctx: &egui::Context) {
        if self.fonts_ready {
            return;
        }
        let code = self.session.prefs.general.interface_language.clone();
        i18n::apply_language(self, ctx, &code);
        self.fonts_ready = true;
        ctx.request_repaint();
    }

    /// Advance the monotonic host clock and the smoothed frame rate, returning the pass time and
    /// the seconds since the previous call (0 when that is not a positive finite number).
    /// Hidden playback is marked so a hidden window's skipped frames are not counted as drops.
    fn logic_clock(&mut self, ctx: &egui::Context) -> (f64, f32) {
        // Monotonic host time. Native and web both call logic once per layout pass and through
        // `run_logic` while hidden; `ctx.input(i.time)` is stale in that second case.
        let now = self.now();
        let dt = (now - self.last_time) as f32;
        let dt = if dt > 0.0 && dt.is_finite() { dt } else { 0.0 };
        if dt > 0.0 {
            self.fps = self.fps * 0.9 + (1.0 / dt).min(480.0) * 0.1;
        }
        self.last_time = now;
        if self.playback.playing && ctx.input(|i| i.viewport().visible()) == Some(false) {
            // Nothing is shown while the window is hidden: not a dropped frame.
            self.playback.hidden = true;
        }
        (now, dt)
    }

    /// Background queues and idempotent deadlines that are safe on every logic call.
    fn logic_background(&mut self, ctx: &egui::Context, now: f64) {
        self.frames.set_context(ctx);
        self.frames.pump(std::time::Duration::from_millis(if self.playback.playing { 24 } else { 40 }));
        self.session.poll_persistence();
        panels::trim_monitor::advance_at(self, now);
        if self.session.trim_play.active() {
            ctx.request_repaint();
        }
        if self.session.persistence.is_some() && self.session.is_dirty() {
            // Keep polling the auto-save worker (status, "also save the project" results) while hidden.
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        self.sync_pool();
        // a frame server rebuilt by sync_pool (another project opened) gets its wake-up now: no
        // poll asks for the next frame, so its finished frames would wait for the mouse (#2438 review)
        self.frames.set_context(ctx);
        updates_ui::tick(self, ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.tick_media_refresh(ctx, now);
    }

    /// Apply engine events that change the active sequence/view, toast or project.
    fn logic_session_events(&mut self) {
        for ev in self.session.drain_events() {
            match ev {
                filmcraft_engine::Event::OpenSequence(seq_id) => {
                    // When both timelines are visible, route `sequence.open` into the focused (or
                    // last-focused) timeline pane so a stale `timeline1_sequence` pin never hides it.
                    let pane = if self.ui.dock.is_visible(PanelKind::Timeline2) {
                        if self.ui.focused.is_timeline() { self.ui.focused } else { self.ui.last_timeline }
                    } else {
                        PanelKind::Timeline
                    };
                    if pane == PanelKind::Timeline2 {
                        self.ui.timeline2_sequence = Some(seq_id.0);
                        self.timeline2_view_of = None;
                        let _ = self.apply_dock(craft::behavior::dock::Action::activate(PanelKind::Timeline2));
                    } else {
                        if self.ui.dock.is_visible(PanelKind::Timeline2) {
                            self.ui.timeline1_sequence = Some(seq_id.0);
                        }
                        self.timeline_view_of = None;
                        self.ui.dock.restore_timeline();
                        let _ = self.apply_dock(craft::behavior::dock::Action::activate(PanelKind::Timeline));
                    }
                    self.last_active_sequence_seen = self.session.state.active_sequence;
                }
                filmcraft_engine::Event::OpenSource(_) | filmcraft_engine::Event::CueSource(_) => {
                    // a project clip in Source replaces Help's example
                    panels::script::close_example(self);
                    let cue = matches!(ev, filmcraft_engine::Event::CueSource(_));
                    let focused = self.ui.focused;
                    // a closed Source panel reopens, and another panel's maximize would hide it
                    if !cue && self.ui.keys.maximized.is_some_and(|p| p != PanelKind::Source) {
                        self.ui.keys.maximized = None;
                    }
                    self.show_panel(PanelKind::Source);
                    // an opened clip takes the keys too, so Space plays it (#3669): key focus moves
                    // into Source's group for one pass; a cue leaves it where it was
                    if cue {
                        let _ = self.apply_dock(craft::behavior::dock::Action::activate(focused));
                        self.ui.focused = focused;
                    } else {
                        self.dock_focus = Some(PanelKind::Source);
                    }
                }
                filmcraft_engine::Event::RevealInProject(item) => self.reveal_in_project(item),
                filmcraft_engine::Event::Toast { message, .. } => self.status(message),
                filmcraft_engine::Event::ProjectChanged { .. } => {}
            }
        }
    }

    /// Run one logic pass in order: retain the later UI clock, poll the native dialog, apply the
    /// logic subsystems (meters and voice-over, the control channel, the commands the framework
    /// fired), advance playback and poll jobs. Safe on hidden logic-only callbacks.
    pub fn logic_inner(&mut self, ctx: &egui::Context) {
        // Remember the pass's clock before anything reads `now()`. A hidden logic-only tick keeps
        // the last UI time (which is stale there), so `now()` never runs behind the host clock.
        self.ui_clock = self.ui_clock.max(ctx.input(|i| i.time));
        // a native file dialog's answer first, so the panels draw what it chose (#260)
        self.poll_native_dialog(ctx);
        // A monitor sets its scrub flag only while it paints a picture. Drop it once the drag has
        // ended, so a monitor that stopped painting (hidden, no picture) cannot hold thumbnails back.
        if !ctx.input(|i| i.pointer.primary_down()) {
            for monitor in &mut self.ui.monitors {
                monitor.editing_picture = false;
            }
        }
        self.logic_theme(ctx);
        let (now, dt) = self.logic_clock(ctx);
        panels::meters::step(self, ctx, dt);
        panels::voiceover::step(self);
        self.theme.sync();
        appearance::save_accepted(self);
        self.drain_control(ctx);
        self.handle_shortcuts(ctx);
        self.logic_background(ctx, now);
        self.logic_session_events();
        self.logic_os_requests(ctx);
        self.advance_playback(ctx);
        // Help's example plays in its private monitor while that shows in Source.
        if panels::script::with_example_monitor(self, |preview| preview.advance_source_playback(ctx)).is_none() {
            self.advance_source_playback(ctx);
        }
        self.poll_jobs(ctx);
    }

    /// Draw one real UI pass. Establish the UI clock offset once, run first-pass input handling
    /// and draw panels under a panic guard.
    fn ui_inner(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.ui_clock_offset.is_none() {
            let egui_time = ui.ctx().input(|input| input.time);
            if egui_time.is_finite() {
                let host = self.clock_start.elapsed().as_secs_f64();
                // Never move host time backwards when a harness clock starts behind it; the host
                // clock stays authoritative in that case.
                self.ui_clock_offset = Some((egui_time - host).max(0.0));
            }
        }
        if !self.fonts_ready {
            ui.ctx().request_repaint();
            return;
        }
        let tag = i18n::bcp47(i18n::lang());
        frame.set_ui_language(Some(tag.as_str()));
        let ctx = ui.ctx().clone();
        if ctx.current_pass_index() == 0 {
            // Whether this frame's input carries a control client's injected input (or the window takes control input
            // only): what it clicks or types is an agent's or a script's. Later passes of the same frame get no new
            // input, so they keep the first pass's answer.
            self.synthetic_pass = self.control_input_only || craft::ui::runtime::windows::WindowHost::of(&ctx).injected_pass();
            // Setup and fresh-input handling happen where `RawInput::events` are available. Pass 1+
            // has no new events and must not re-run a click, shortcut or drop.
            self.apply_prefs(&ctx);
            self.keep_timeline_setup(ctx.input(|i| i.pointer.any_down()), false);
            self.sync_timeline_view();
            self.ui.script.sync_project(&self.session.project_instance, &self.session.state.script_tabs);
            self.ui.project_panel.sync_project(&self.session.project_instance);
            panels::metadata::follow_selection(self, &ctx);
            self.handle_drops(&ctx);
            menu_model::sync(self, &ctx);
            self.scrub_audio(&ctx);
        }
        // A panic in one panel must not close the app (losing unsaved work) or leave a blank
        // window: catch it, keep the session, and say what happened.
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.frame(ui))) {
            // the hook's record of a panic, else the payload of an unwind that did not panic (`injected_fault`)
            let raised = payload.downcast_ref::<String>().cloned();
            self.ui_error = Some(craft::platform::logs::crash::take_last().or(raised).unwrap_or_else(|| "unknown error".into()));
            self.playback.playing = false;
        }
        // Leaving Lined Script leaves Help's practice; its session goes once no example shows in Source either.
        if !ctx.will_discard() {
            if !self.ui.script.shown_in(ctx.cumulative_pass_nr()) {
                self.ui.script.leave_practice();
            }
            if !self.ui.script.is_practicing() && panels::script::example_monitor(self).is_none() {
                self.script_practice = None;
            }
        }
        // Files the window took in this pass (no panel's own target did) import now, not a frame
        // later: a drop is reported once and nothing may be waiting to wake the next frame.
        self.handle_drops(&ctx);
        self.error_window(ui);
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notices::show(self, ui.ctx()))).is_err() {
            log::warn!("the notice window panicked");
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| graphics_notice::show(self, ui.ctx()))).is_err() {
            // a broken notice must not take the session down: drop it
            self.graphics_notice = None;
        }
        // Only the web renders queued frames in the UI pass (`pump`): poll for them there. Native
        // workers wake the UI when a frame is done, so a backlog (thumbnails after launch, slow
        // effects) doesn't run empty passes at 60 Hz beside them (#1142, #1606).
        if cfg!(target_arch = "wasm32")
            && let Some(delay) = self.frames.pump_delay()
        {
            ctx.request_repaint_after(delay);
        }
        // Answers the input waiters and issues the screenshots of the pass.
        self.control_after_pass(&ctx);
    }
}

impl eframe::App for FilmcraftApp {
    /// Before each frame: hand the runtime the app's input (`framework::before_input`), note the
    /// root window's focus and record the facts of the frame's raw events the app reads later.
    /// Under `--control-input-only` the runtime drops the window system's input
    /// (`WindowInput::Dropped`).
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        crate::framework::before_input(ctx, self);
        self.cut_chords = [self.cut_chords[1], keys::is_cut_chord(&raw_input.events)];
        self.native_window_focused = Some(raw_input.focused);
        crate::framework::restore_dropped_paste_press(ctx, raw_input);
        crate::framework::note_press_suffix(ctx, &raw_input.events);
        crate::framework::note_escape(ctx, &raw_input.events);
    }

    /// Eframe's hidden logic callback: run the logic pass. The root window's close path runs last.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.logic_inner(ctx);
        crate::framework::close_path(ctx, self);
    }

    /// Shut the session down so its recovery journal is flushed or removed, and start an
    /// update that waits for the exit.
    fn on_exit(&mut self) {
        self.cancel_control();
        self.remember_layout();
        self.keep_timeline_setup(false, true);
        // Flush the recovery journal and stop the auto-save worker; a session with nothing unsaved
        // removes its journal, one with unsaved changes keeps it for the next launch.
        self.session.shutdown();
        // An update waiting for the exit starts its install helper now.
        crate::updates_ui::exiting(self);
        // The one path macOS has: its quit ends the process after this, before `run_native`
        // returns, so the Nightly session record is finished here (and once, everywhere else).
        crate::exit_hook::run_once();
    }

    /// Eframe's UI entry: hand the runtime the root's native window, draw `ui_inner`, then show the file panels the
    /// pass asked for.
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::framework::before_ui(&ui.ctx().clone(), frame);
        self.ui_inner(ui, frame);
        #[cfg(not(target_arch = "wasm32"))]
        self.pump_file_panels(ui.ctx(), frame);
    }
}
