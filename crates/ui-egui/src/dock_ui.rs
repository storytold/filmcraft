//! FilmCraft's panels in craft-ui's `DockArea`. craft-ui draws the frames, tab strips, panel menus,
//! floating windows and drag previews and owns the gestures; FilmCraft draws the panel bodies, the
//! Timeline's sequence tabs in its group header and the rows of each panel's menu, and maps its
//! control commands onto craft-ui's dock commands.
//!
//! `ui.dock` stays the saved source of truth: the area shows a live `Workspace` that follows it
//! and writes nothing itself, and every change it reports runs through `window.dockAction`.

use std::sync::Arc;

use craft::behavior::DockSide;
use craft::behavior::dock::{Action, Layout, Node, Permissions};
use craft::host::target::WindowKind;
use craft::ui::contract::{Bind, BodyCx, Tracked};
use craft::ui::docking::{
    DividerKind, DockCommands, DockConfig, DockEvent, DockPanels, DockScene, DockSizes, DockTo, DragUnit, FloatSpace, HeaderPlace, PanelSpec, PanelSpecs,
    SourceKind, actions, move_actions,
};
use craft::ui::menu::PanelRow;
use craft::ui::patterns::dock::{DockArea, WindowEvents};
use craft::ui::runtime::commands::{CommandScope, FirePhase, FireSource, Fired};
use craft::ui::runtime::windows::ResizeEdge;
use craft::ui::tabs::{DocumentTabsEvent, PanelTabLook};
use egui::{Rect, Sense};
use serde_json::{Value, json};

use crate::dock::{self, LayoutExt as _, PanelKind};
use crate::{FilmcraftApp, panels};

/// The label of the main window's dock area.
pub(crate) const DOCK_KEY: &str = "Panels";

/// `a`/`b` per split level from the root, as in `dock.gutter.<path>`.
fn path_id(path: &[bool]) -> String {
    path.iter().map(|second| if *second { 'b' } else { 'a' }).collect()
}

/// FilmCraft's `window.panel.*` control commands: the docking vocabulary of its control channel.
const PANEL_COMMANDS: [&str; 9] = [
    "window.panel.move",
    "window.panel.float",
    "window.panel.dock",
    "window.panel.activate",
    "window.panel.close",
    "window.panel.closeGroup",
    "window.panel.closeOthers",
    "window.panel.minimize",
    "window.panel.layout",
];

/// The panels' specs the dock area reads: each panel's tab title and the kind of OS window it
/// floats in. While no sequence is open the Timeline's tab says so.
#[derive(Clone, Debug, Default, PartialEq, craft::ui::contract::PlainData)]
pub(crate) struct FilmSpecs {
    timeline_title: Option<String>,
    /// Each bin panel's title by its number, "Bin: name" as production titles a bin's window.
    bin_titles: Vec<(u32, String)>,
    /// The code of the language the titles are in: the dock reads the specs again when it changes.
    language: String,
    show_english_labels: bool,
}

impl PanelSpecs<PanelKind> for FilmSpecs {
    fn spec(&self, panel: &PanelKind) -> PanelSpec {
        let bin_title = |n: u32| self.bin_titles.iter().find(|(held, _)| *held == n).map(|(_, title)| title.clone());
        let title = match (panel, &self.timeline_title) {
            (PanelKind::Timeline, Some(title)) => title.clone(),
            (PanelKind::Bin(n), _) if let Some(title) = bin_title(*n) => title,
            _ => crate::i18n::display_name(panel.title(), self.show_english_labels).into_owned(),
        };
        // The video viewers float as document windows, say on a second display; the other panels
        // are tool windows.
        let kind = match panel {
            PanelKind::Program | PanelKind::Source | PanelKind::ReferenceMonitor | PanelKind::LumetriScopes => WindowKind::Document,
            _ => WindowKind::Tool,
        };
        // A panel the shortcut presets give shortcuts of its own is an instance of its scope: they match while focus
        // is in it, over the application's.
        let scope = filmcraft_engine::shortcuts::PANELS.iter().find(|name| **name == panel.context_name()).map(|name| CommandScope::new(name));
        let spec = PanelSpec::new(title).window_kind(kind).allow_native(true).host_body().command_scope(scope);
        match panel {
            PanelKind::Bin(_) => spec.float_size(crate::dock::bin_float_size()),
            _ => spec,
        }
    }
}

pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if id == "window.dockAction" {
        return Some((|| {
            let value = params.get("action").cloned().ok_or("missing docking action")?;
            let action = serde_json::from_value(value).map_err(|error| format!("invalid docking action: {error}"))?;
            app.apply_dock(action)?;
            Ok(Value::Null)
        })());
    }
    if matches!(id, "window.dockPanel" | "window.floatPanel" | "window.closePanel") {
        return Some(alias(app, ctx, id, params));
    }
    if PANEL_COMMANDS.contains(&id) {
        return Some(app.run_panel_command(ctx, id, params).map(|()| Value::Null));
    }
    None
}

/// The panel named by `params[key]`, if given.
fn panel_param(params: &Value, key: &str) -> Result<Option<PanelKind>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_str().and_then(PanelKind::from_name).map(Some).ok_or_else(|| format!("unknown {key} panel")),
    }
}

/// The side a `zone` names: `center` (or `tab`) joins the anchor's tabs. `left` and `right` are
/// the start and end sides in reading order.
fn side_of(zone: &str) -> Result<DockSide, String> {
    match zone.to_ascii_lowercase().as_str() {
        "center" | "tab" => Ok(DockSide::Center),
        "left" | "start" => Ok(DockSide::Start),
        "right" | "end" => Ok(DockSide::End),
        "top" => Ok(DockSide::Top),
        "bottom" => Ok(DockSide::Bottom),
        _ => Err("unknown docking zone".into()),
    }
}

/// Where `params` dock a panel: into the anchor's tabs (before `before`), beside the anchor on its
/// `zone`, along that edge of the whole workspace without an anchor, else back to the docked
/// layout.
fn destination(params: &Value) -> Result<DockTo<PanelKind>, String> {
    let side = match params.get("zone") {
        None | Some(Value::Null) => None,
        Some(value) => Some(side_of(value.as_str().ok_or("zone must be a string")?)?),
    };
    let before = panel_param(params, "before")?;
    match panel_param(params, "anchor")? {
        Some(anchor) => match side {
            None | Some(DockSide::Center) => Ok(DockTo::tabs(anchor, before)),
            Some(_) if before.is_some() => Err("before applies to the anchor's tabs".into()),
            Some(side) => Ok(DockTo::beside(anchor, side)),
        },
        None if before.is_some() => Err("before needs an anchor panel".into()),
        None => match side {
            None | Some(DockSide::Center) => Ok(DockTo::Docked),
            Some(side) => Ok(DockTo::Edge(side)),
        },
    }
}

/// FilmCraft's own docking commands, as its `window.panel.*` commands. `panel` defaults to the
/// focused panel.
fn alias(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Result<Value, String> {
    let panel = panel_param(params, "panel")?.unwrap_or(app.ui.focused);
    let mut command = if params.is_object() { params.clone() } else { json!({}) };
    command["panel"] = json!(panel.id());
    match id {
        "window.closePanel" => app.run_panel_command(ctx, "window.panel.close", &command)?,
        "window.floatPanel" => match params.get("rect") {
            None => app.run_panel_command(ctx, "window.panel.float", &command)?,
            Some(value) => {
                let rect = serde_json::from_value::<[f32; 4]>(value.clone()).map_err(|_| "rect must contain four finite numbers")?;
                if !rect.iter().all(|v| v.is_finite()) {
                    return Err("rect must contain four finite numbers".into());
                }
                app.apply_dock(Action::float(panel, dock::rect_of(rect)))?;
            }
        },
        _ => app.run_panel_command(ctx, "window.panel.dock", &command)?,
    }
    Ok(json!({"panel": panel.id()}))
}

/// Keep one docked destination available for dragging floating panels back into the workspace:
/// no move or float may leave the frame tree empty. Closing the last docked panel stays allowed.
fn check_last_docked(before: &Layout<PanelKind>, action: &Action<PanelKind>, after: &Layout<PanelKind>) -> Result<(), String> {
    let closing = matches!(action, Action::Close { .. } | Action::CloseGroup { .. } | Action::CloseWindow { .. } | Action::CloseOthers { .. });
    if !closing && before.root.is_some() && after.root.is_none() {
        return Err("the last docked panel must remain in the workspace".into());
    }
    Ok(())
}

impl FilmcraftApp {
    /// A layout action from the dock area, through the command path the control channel uses.
    fn dock_command(&mut self, ctx: &egui::Context, action: Action<PanelKind>) -> Result<(), String> {
        let value = serde_json::to_value(action).map_err(|error| error.to_string())?;
        crate::menus::invoke(self, ctx, "window.dockAction", json!({"action": value})).map(|_| ())
    }

    /// Run one of FilmCraft's `window.panel.*` commands on the current layout, all or nothing.
    /// Workspaces are FilmCraft's own (Window ▸ Workspaces).
    pub(crate) fn run_panel_command(&mut self, ctx: &egui::Context, id: &str, params: &Value) -> Result<(), String> {
        if id == "window.panel.layout" {
            let value = params.get("action").cloned().ok_or("missing docking action")?;
            let action = serde_json::from_value(value).map_err(|error| format!("invalid docking action: {error}"))?;
            return self.apply_dock(action);
        }
        let panel = panel_param(params, "panel")?.ok_or("missing panel")?;
        // A closed panel reopens through FilmCraft's own path: where it was, floating again if it
        // was closed floating (#1985).
        if id == "window.panel.activate" {
            if !self.ui.dock.contains(&panel) {
                self.show_panel(panel);
                return Ok(());
            }
            return self.apply_dock(Action::activate(panel));
        }
        let command = match id {
            "window.panel.float" if params.get("group").and_then(Value::as_bool) == Some(true) => Some(DockCommands::FloatGroup),
            "window.panel.float" => Some(DockCommands::FloatPanel),
            "window.panel.close" => Some(DockCommands::ClosePanel),
            "window.panel.closeGroup" => Some(DockCommands::CloseGroup),
            "window.panel.closeOthers" => Some(DockCommands::CloseOthers),
            "window.panel.minimize" => match params.get("minimized").and_then(Value::as_bool) {
                Some(minimized) => return self.apply_dock(Action::set_minimized(panel, minimized)),
                None => Some(DockCommands::ToggleMinimized),
            },
            _ => None,
        };
        let fallback;
        let space = match &self.dock_float_space {
            Some(space) => space,
            None => {
                fallback = FloatSpace::new(self.float_bounds(ctx), &DockSizes::of(ctx));
                &fallback
            }
        };
        let permissions = |_: &PanelKind| Permissions::ALL;
        let scene = DockScene::new(&self.ui.dock, space, false, &permissions).floated(self.dock_live.floated());
        let list = match command {
            Some(command) => actions(&scene, command, &panel),
            None => move_actions(&scene, &DragUnit::Panel(panel), destination(params)?),
        }
        .map_err(|error| error.to_string())?;
        self.apply_dock_all(list)
    }

    /// Where floating windows may go: the window's content below the shell's title slot.
    pub(crate) fn float_bounds(&self, ctx: &egui::Context) -> Rect {
        ctx.content_rect()
    }

    pub fn apply_dock(&mut self, action: Action<PanelKind>) -> Result<(), String> {
        self.apply_dock_all(vec![action])
    }

    /// Clicking the Timeline brings the Program monitor to the front of its tab group, as in
    /// Premiere, so the frame being edited is on show (#3653). The focus stays on the Timeline.
    /// Only a tab behind another in a docked group: not when Program is floating, closed, already
    /// in front, in a group the user collapsed (minimized, icon-only column or accordion), or in the
    /// Timeline's own group (fronting it would hide the Timeline).
    fn raise_program_for_timeline(&mut self) {
        let dock = &self.ui.dock;
        if dock.is_visible(PanelKind::Program) || tab_group(dock, PanelKind::Program).is_none_or(|group| group.contains(&PanelKind::Timeline)) {
            return;
        }
        // Program's tab comes to the front without taking the focus from the Timeline.
        let focus = self.dock_focus;
        if let Err(error) = self.apply_dock(Action::activate(PanelKind::Program)) {
            log::warn!("could not bring the Program monitor to the front: {error}");
        }
        self.dock_focus = focus;
    }

    fn apply_dock_all(&mut self, actions: Vec<Action<PanelKind>>) -> Result<(), String> {
        let mut layout = self.ui.dock.clone();
        let mut relocating = false;
        let mut closed_floating = self.ui.closed_floating.clone();
        for action in &actions {
            relocating |= matches!(action, Action::Move { .. } | Action::Float { .. } | Action::MoveGroup { .. } | Action::MoveWindow { .. });
            // a panel closed while floating remembers where; closed while docked, it forgets (#1985)
            for panel in layout.closed_by(action).map_err(|error| error.to_string())? {
                closed_floating.retain(|(p, _)| *p != panel);
                if let Some(window) = layout.floating.iter().find(|window| window.contains(&panel)) {
                    closed_floating.push((panel, dock::array_of(window.rect)));
                }
            }
            let before = layout.clone();
            layout.apply(action.clone()).map_err(|error| error.to_string())?;
            check_last_docked(&before, action, &layout)?;
        }
        self.ui.dock = layout;
        self.ui.closed_floating = closed_floating;
        // As in production, an applied Activate brings its panel forward: for a panel in a
        // floating window the next dock pass raises that window once. A docked panel's tab is
        // already in front. A window already open keeps key focus where it was; a new one takes it
        // from a control that has it, and gives it back when it closes.
        if let Some(panel) = actions.iter().rev().find_map(|action| match action {
            Action::Activate { panel, .. } => Some(*panel),
            _ => None,
        }) && self.ui.dock.floating.iter().any(|window| window.contains(&panel))
        {
            self.dock_raise = Some(panel);
        }
        // The live workspace takes the same actions, so its floating windows keep their ids.
        let _ = Arc::make_mut(&mut self.dock_live).apply_all(actions, false, |_| Permissions::ALL);
        self.sync_live();
        if relocating || self.ui.keys.maximized.is_some_and(|panel| !self.ui.dock.is_docked(panel)) {
            self.ui.keys.maximized = None;
        }
        Ok(())
    }

    /// The open sequences in tab order, as `(project item id, name)`.
    fn open_sequences(&self) -> Vec<(u64, String)> {
        self.session
            .state
            .open_sequences
            .iter()
            .filter_map(|id| {
                self.session
                    .project
                    .item(*id)
                    .filter(|item| matches!(item.kind, filmcraft_project::ItemKind::Sequence(_)))
                    .map(|item| (id.0, item.name.clone()))
            })
            .collect()
    }

    pub(crate) fn dock_area(&mut self, ui: &mut egui::Ui, body: Rect) {
        let ctx = ui.ctx().clone();
        let open = self.open_sequences();
        let active = self.session.state.active_sequence.map(|id| id.0);
        let timeline_title = open.is_empty().then(|| crate::sequence_tabs::empty_label(self.session.prefs.general.show_english_labels));
        if self.dock_specs.timeline_title != timeline_title {
            self.dock_specs.edit(|specs| specs.timeline_title = timeline_title);
        }
        let bin_titles = panels::project::bin_titles(self);
        if self.dock_specs.bin_titles != bin_titles {
            self.dock_specs.edit(|specs| specs.bin_titles = bin_titles);
        }
        let language = crate::i18n::code(crate::i18n::lang());
        let show_english = self.session.prefs.general.show_english_labels;
        if self.dock_specs.language != language || self.dock_specs.show_english_labels != show_english {
            self.dock_specs.edit(|specs| {
                specs.language = language.to_owned();
                specs.show_english_labels = show_english;
            });
        }
        // A bin panel whose bin is gone closes.

        let gone: Vec<PanelKind> = self
            .ui
            .dock
            .panels()
            .into_iter()
            .filter(|panel| matches!(panel, PanelKind::Bin(n) if panels::project::bin_panel_gone(self, *n)))
            .copied()
            .collect();
        for panel in gone {
            if let Err(error) = self.apply_dock(Action::close(panel)) {
                log::warn!("could not close the panel of a bin that is gone: {error}");
            }
        }
        self.sync_live();
        let maximized = self.ui.keys.maximized.filter(|panel| self.ui.dock.is_docked(*panel));
        let workspace = Arc::clone(&self.dock_live);
        let specs = std::mem::replace(&mut self.dock_specs, Tracked::new(FilmSpecs::default()));
        // FilmCraft's window is all groups: drops on all four window edges, Ctrl/Cmd-drag undocks,
        // a release over no target cancels, and a floating window's title bar only moves it. The
        // groups' tabs are FilmCraft's: labels on the panel surface, the shown one underlined, and
        // the panel menu button is production's ≡. The focused panel's group is outlined, as
        // production framed it.
        let config = DockConfig::default()
            .tab_look(PanelTabLook::Underline)
            .panel_menu_icon(craft::behavior::IconId::new("menu"))
            // The three-line mark at the icon size, as production's 12 × 9 hamburger beside the tabs.
            .panel_menu_glyphs(craft::ui::style::GlyphRole::Tool)
            .current_outline(true)
            // Production's panel menus opened with Close Panel, Undock Panel and Maximize Frame, then the panel's rows.
            .menu_order(craft::ui::docking::DockMenuOrder::DockFirst)
            .side_edge_zones(true)
            .new_dock_zones(false)
            .maximize_item(true)
            .close_others_item(true)
            .float_on_empty_drop(false)
            .title_bar_docks(false)
            .wheel_selects_tabs(true);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("filmcraft-dock-area"));
        child.set_clip_rect(body.intersect(ui.clip_rect()));
        let focus = self.dock_focus_pass;
        let raise = self.dock_raise_pass;
        let focused = self.ui.focused;
        // Program can be hidden or show the trim, slip or multicamera view without a
        // sequence picture. A scope uses a picture selected in this dock pass; one that has to
        // run before Program gets the last pass's selection (`FilmPanels::body`).
        let previous_program = (self.program_shown.take(), self.program_plan_requested.take());
        // A device error can arrive while Program is hidden. Retire its textures
        // before any panel in this pass can refer to their registrations.
        self.drop_broken_gpu();
        let mut panels = FilmPanels {
            app: self,
            open,
            active,
            seq_events: Vec::new(),
            window_keys: Vec::new(),
            deferred_scopes: Vec::new(),
            previous_program,
            scopes_ran_early: false,
            program_visited: false,
        };
        let mut area = DockArea::new(DOCK_KEY, Bind::given(workspace), &specs, &mut panels, config).current_panel(focused);
        if let Some(panel) = maximized {
            area = area.maximized(panel);
        }
        if let Some(panel) = focus {
            area = area.focus(panel);
        }
        if let Some(panel) = raise {
            area = area.raise(panel);
        }
        let output = area.show(&mut child);
        // Color places Scopes before Program. Complete those docked bodies with the
        // original child IDs, layers and clipping after Program has selected its frame.
        for (panel, mut child, rect) in std::mem::take(&mut panels.deferred_scopes) {
            panels::show(panels.app, &mut child, panel, rect);
        }
        let FilmPanels { seq_events, scopes_ran_early, window_keys, .. } = panels;
        // Scopes that ran before Program saw the last pass's selection: draw them again once it changed.
        if scopes_ran_early && previous_program != (self.program_shown, self.program_plan_requested) {
            ctx.request_repaint();
        }
        self.dock_specs = specs;
        self.dock_id = Some(output.response.id);
        self.dock_windows = output.windows;
        if output.float_space.is_some() {
            self.dock_float_space = output.float_space;
        }
        // A press in a group's body or a click on its tab focuses its panel; a panel the app focused
        // itself (Source after `source.open`) keeps the focus otherwise.
        // Key focus that moved into another group without a press (an automation click on a
        // control, the keyboard) focuses that group's panel too.
        let key_focus = output.focused;
        // A focus the app set itself since the last pass (Source after `source.open`) stays: the key focus
        // left behind in another group is not a move to it.
        let focus_id = egui::Id::unique("filmcraft-dock-last-focused");
        // The frame the app last moved it in: a later pass of that frame can still bring key focus that predates the
        // move (a Timeline clip's, from an access click), which must not undo it either.
        let moved_frame_id = egui::Id::unique("filmcraft-dock-app-focus-frame");
        let frame = ctx.cumulative_frame_nr();
        let app_moved_now = ctx.data(|d| d.get_temp::<PanelKind>(focus_id)).is_some_and(|last| last != self.ui.focused);
        if app_moved_now {
            ctx.data_mut(|d| d.insert_temp(moved_frame_id, frame));
        }
        let app_moved_focus = app_moved_now || ctx.data(|d| d.get_temp::<u64>(moved_frame_id)) == Some(frame);
        // Only input moves it: a frame with no event leaves the focus where the app put it. The key focus
        // an access click gives a part arrives in the frame's next pass (a Timeline clip) or in the next
        // frame (a row of a bin panel), neither with events of its own, so the first pass of this frame
        // and of the one before answer for it.
        if ctx.current_pass_index() == 0 {
            let now = ctx.input(|i| !i.events.is_empty());
            self.dock_frame_input = now || self.dock_last_frame_input;
            self.dock_last_frame_input = now;
        }
        let has_input = self.dock_frame_input;
        let moved = key_focus.filter(|panel| !app_moved_focus && has_input && self.dock_key_focus != key_focus && *panel != self.ui.focused);
        // The key focus blinks off for a pass between two frames of the same control: only a group it
        // names is remembered, so it coming back to the same group is no move.
        if key_focus.is_some() {
            self.dock_key_focus = key_focus;
        }
        if let Some(panel) = output.picked.or(output.pressed).or(moved) {
            self.ui.focused = panel;
            if panel == PanelKind::Timeline {
                self.raise_program_for_timeline();
            }
        }
        let focused_now = self.ui.focused;
        ctx.data_mut(|d| d.insert_temp(focus_id, focused_now));
        // The fallback delivers a drop once. Keep it until root input drains it, even if
        // another layout pass publishes an empty output before the next root frame.
        self.window_files.extend(output.window_files.into_iter().flat_map(|drop| drop.files));
        if !self.window_files.is_empty() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        if let Some(error) = output.error {
            self.ui.status = error.error.to_string();
        }
        for event in output.events {
            match event {
                DockEvent::ToggleMaximize { panel, .. } => {
                    panels::keyboard::toggle_maximize(self, panel);
                }
                // FilmCraft asks for no destination: a panel or group moves by its tab or bar.
                DockEvent::PanelCommand { .. } => self.ui.status = tl!("Drag the tab to move the panel").into(),
                _ => {}
            }
        }
        // The area's actions include the picks its focus request and the user's tab clicks made,
        // already in front: they ask for no new focus, or the request would repeat every pass.
        // A body's requests are the app's own and do.
        let focus = self.dock_focus;
        let taken = output.actions.len();
        for (index, action) in output.actions.into_iter().chain(output.requested).enumerate() {
            for action in self.close_keeping_timeline(action) {
                if let Err(error) = self.dock_command(&ctx, action) {
                    self.ui.status = error;
                }
            }
            if index + 1 == taken {
                self.dock_focus = focus;
            }
        }
        // A press on a sequence tab is no press on the group's body: the Timeline takes the focus.
        if seq_events.iter().any(|event| matches!(event, DocumentTabsEvent::Selected(_) | DocumentTabsEvent::Activated(_))) {
            let _ = self.apply_dock(Action::activate(PanelKind::Timeline));
            self.ui.focused = PanelKind::Timeline;
            self.raise_program_for_timeline();
        }
        crate::sequence_tabs::apply(self, &ctx, seq_events);
        // Use the visible tabs after this pass's dock actions.
        self.run_forwarded_keys(&ctx, window_keys, output.window_events);
    }

    /// The Timeline's tabs stand for its open sequences: a close from the dock area (Close Panel,
    /// a group, window or Close Other Panels item) that would remove the Timeline while a sequence
    /// is open closes the active sequence instead, and the Timeline stays. The other panels the
    /// action covers still close.
    fn close_keeping_timeline(&mut self, action: Action<PanelKind>) -> Vec<Action<PanelKind>> {
        if self.session.state.active_sequence.is_none() {
            return vec![action];
        }
        let closed = match self.ui.dock.closed_by(&action) {
            Ok(closed) if closed.contains(&PanelKind::Timeline) => closed,
            _ => return vec![action],
        };
        if let Err(error) = self.session.execute("sequence.close", json!({})) {
            self.ui.status = error.to_string();
        }
        closed.into_iter().filter(|panel| *panel != PanelKind::Timeline).map(Action::close).collect()
    }

    fn key_panel(&self, anchor: PanelKind) -> Option<PanelKind> {
        let window = self.ui.dock.floating.iter().find(|w| w.contains(&anchor))?;
        window.panels().copied().filter(|&p| self.ui.dock.is_visible(p)).min_by_key(|&p| p != self.ui.focused)
    }

    /// Runs both the commands the window fired and the key presses it left over: the press
    /// of each chord bound to a command that runs now, once, with the phase the press has (a repeat
    /// stays a repeat, so a transport command runs once per press as it does in the main window).
    /// The dock gives each window's events with the modifiers held in it; a window whose text field
    /// has the keys forwards nothing, so typing never reaches this. A frame's events replay once,
    /// however many passes the dock runs in it: later passes get no new input, so only the first
    /// pass runs them, and the frame marker held here (not egui temp storage) also stops a
    /// repeated run of the body within that pass from running them again.
    fn run_forwarded_keys(&mut self, ctx: &egui::Context, mut batches: Vec<WindowKeys>, windows: Vec<WindowEvents<PanelKind>>) {
        if (batches.is_empty() && windows.is_empty()) || self.control_input_only || self.dialog_holds_input() {
            return;
        }
        if ctx.current_pass_index() != 0 {
            return;
        }
        let frame = ctx.cumulative_frame_nr();
        if self.dock_forwarded_keys_frame == Some(frame) {
            return;
        }
        self.dock_forwarded_keys_frame = Some(frame);
        let Some(keymap) = craft::ui::runtime::commands::keymap(ctx) else { return };
        let platform = keymap.platform();
        let layout = craft::keymap::Layout::new();
        for window in windows {
            let Some(panel) = self.key_panel(window.panel) else { continue };
            let active = craft::keymap::Active::panel(panel.context_name());
            // A step left to the dock and a cut already fired by the runtime can arrive
            // together. Match each leftover to its own event before merging the two streams.
            let batch = match batches.iter().position(|b| self.key_panel(b.panel) == Some(panel)) {
                Some(i) => &mut batches[i],
                None => {
                    let i = batches.len();
                    batches.push(WindowKeys { panel, commands: Vec::new(), events: Vec::new() });
                    &mut batches[i]
                }
            };
            let mut events = batch.events.iter();
            for event in window.events {
                let egui::Event::Key { pressed: true, repeat, .. } = &event else { continue };
                let Some(input) = craft::keymap::KeyInput::from_egui(&event, platform) else { continue };
                let run = layout.candidates(&input).into_iter().find_map(|chord| {
                    // The runtime keymap allows fallthrough to unrelated panels. FilmCraft
                    // only accepts this panel's bindings and application shortcuts.
                    let accept = |command: &craft::keymap::CommandRef| {
                        let Some(def) = keymap.bindable(command) else { return false };
                        keymap.bindings(command).iter().any(|binding| {
                            let scope = binding.scope_or(&def.scope);
                            (scope.is_app() || scope.as_str() == panel.context_name())
                                && binding.trigger.single_chord().is_some_and(|key| key.effective(platform) == chord.effective(platform))
                        }) && craft::ui::runtime::commands::resolve(ctx, command.clone()).enabled
                    };
                    let command = match keymap.lookup_where(&chord, false, &active, &[], &accept) {
                        craft::keymap::Lookup::Run(command) => command,
                        craft::keymap::Lookup::Cycle(commands) => commands.into_iter().next()?,
                        _ => return None,
                    };
                    Some((command, chord))
                });
                let Some((command, chord)) = run else { continue };
                let phase = if *repeat { FirePhase::Repeat } else { FirePhase::Press };
                let mut fired = Fired::new(command, FireSource::Key, phase, ctx.input(|input| input.time)).mods(chord.mods);
                // egui recomputes the repeat flag after the runtime records the raw event.
                // Only the delivered event decides the phase.
                fired.place = events.find_map(|(at, raw)| {
                    let mut raw = raw.clone();
                    let egui::Event::Key { repeat: held, .. } = &mut raw else { return None };
                    *held = *repeat;
                    (raw == event && !batch.commands.iter().any(|f| f.place == Some(*at))).then_some(*at)
                });
                batch.commands.push(fired);
            }
        }
        for mut batch in batches {
            let Some(panel) = self.key_panel(batch.panel) else { continue };
            let active = craft::keymap::Active::panel(panel.context_name());
            let shortcuts = self.session.shortcuts.keymap();
            batch.commands.sort_by_key(|f| f.place.unwrap_or(usize::MAX));
            for mut fired in batch.commands {
                // The runtime may use a binding from another panel. FilmCraft's shortcut map
                // disables panel fallthrough. Recheck only ordinary presses it defines.
                let event = batch.events.iter().find(|(at, _)| Some(*at) == fired.place);
                if !fired.from_hold
                    && !fired.alt_variant
                    && !fired.cycle
                    && let Some((_, e @ egui::Event::Key { pressed: true, .. })) = event
                    && let Some(input) = craft::keymap::KeyInput::from_egui(e, platform)
                    && let Some(chord) = layout.candidates(&input).into_iter().find(|c| shortcuts.holders(c).contains(&fired.command))
                {
                    match shortcuts.lookup_where(&chord, false, &active, &[], &|c| craft::ui::runtime::commands::resolve(ctx, c.clone()).enabled) {
                        craft::keymap::Lookup::Run(command) => fired.command = command,
                        craft::keymap::Lookup::None => continue,
                        _ => {}
                    }
                }
                self.fired.push((Some(panel), fired));
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
        }
    }
}

struct WindowKeys {
    panel: PanelKind,
    commands: Vec<Fired>,
    events: Vec<(usize, egui::Event)>,
}

/// FilmCraft's side of the dock area for one pass.
struct FilmPanels<'a> {
    window_keys: Vec<WindowKeys>,
    deferred_scopes: Vec<(PanelKind, egui::Ui, Rect)>,
    /// Program's picture and whether it asked for a plan, as the last pass left them.
    previous_program: (Option<crate::frames::FrameKey>, Option<i64>),
    scopes_ran_early: bool,
    program_visited: bool,
    app: &'a mut FilmcraftApp,
    /// The open sequences, `(project item id, name)`, in tab order.
    open: Vec<(u64, String)>,
    /// The active sequence's project item id.
    active: Option<u64>,
    /// What the sequence tabs reported this pass.
    seq_events: Vec<DocumentTabsEvent<u64>>,
}

impl FilmPanels<'_> {
    /// The position of the floating window holding `panel` in `ui.dock.floating`.
    fn window_of(&self, panel: &PanelKind) -> Option<usize> {
        self.app.ui.dock.floating.iter().position(|window| window.contains(panel))
    }

    /// The Timeline's rows: what the sequence and the track display offer, each keyed
    /// `panel.menu.Timeline.<part>`.
    fn timeline_rows(&self) -> Vec<PanelRow> {
        let row = |part: &str, command: &str| PanelRow::keyed(part, PanelRow::Command(command.into()));
        let mut rows = vec![
            PanelRow::Separator,
            row("revealSequence", "sequence.revealInProject"),
            row("videoThumbnails", "timeline.videoThumbnails"),
            row("audioWaveforms", "timeline.audioWaveforms"),
            row("videoNames", "timeline.videoNames"),
            row("audioNames", "timeline.audioNames"),
            row("workAreaBar", "sequence.workAreaBar"),
        ];
        // The Timeline's tabs are its open sequences: its closing rows close the active one and keep the
        // panel. Keyed as the dock's closing rows, they head the menu in their place (DockMenuOrder::DockFirst).
        if self.app.session.state.active_sequence.is_some() {
            rows.push(row("close", "sequence.close"));
            rows.push(row("closeOthers", "sequence.closeOthers"));
        }
        rows
    }
}

impl DockPanels<PanelKind> for FilmPanels<'_> {
    fn body(&mut self, panel: &PanelKind, ui: &mut egui::Ui, _cx: &mut BodyCx<'_>) {
        crate::framework::app_style(ui);
        // A key the child runtime dispatched is absent from the dock's leftover events.
        // Take it before the frame output loses the viewport that supplied it.
        if ui.ctx().viewport_id() != egui::ViewportId::ROOT {
            let commands = craft::ui::runtime::commands::take_key_fired(ui.ctx());
            if !commands.is_empty() {
                self.window_keys.push(WindowKeys { panel: *panel, commands, events: craft::ui::runtime::keys::pass_events(ui.ctx()) });
            }
        }
        let rect = ui.max_rect();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("panel", panel.id())));
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        // The Timeline is FilmCraft's document view: Tab stays in egui for it; the edit chords run as commands.
        if *panel == PanelKind::Timeline {
            crate::framework::host_canvas(ui.ctx(), child.scope_id());
        }
        if *panel == PanelKind::Program {
            self.program_visited = true;
        }
        let scopes = *panel == PanelKind::LumetriScopes
            || (*panel == PanelKind::ReferenceMonitor && self.app.ui.panels.reference.display == panels::panel_state::RefDisplay::Scopes);
        let before_program = scopes
            && !self.program_visited
            && panels::monitor_view::uses_gpu_compositor(self.app, panels::monitor::Which::Program, &self.app.ui.program)
            && self.app.ui.dock.is_visible(PanelKind::Program);
        // Never move a panel out of a floating window's own paint callback.
        if before_program && !ui.is_sizing_pass() && ui.ctx().viewport_id() == egui::ViewportId::ROOT && self.app.ui.dock.is_docked(*panel) {
            self.deferred_scopes.push((*panel, child, rect));
        } else if before_program {
            // These scopes can't wait for Program. They reuse its last picture, which is checked
            // against this pass's frame and revision, and wait for the plan it asked for last
            // time rather than requesting a frame of their own.
            let (shown, requested) = self.previous_program;
            let frame = self.app.session.sequence_rate().frame_at(self.app.session.playhead());
            self.app.program_shown = shown;
            self.app.program_plan_requested = requested.map(|_| frame);
            panels::show(self.app, &mut child, *panel, rect);
            self.app.program_shown = None;
            self.app.program_plan_requested = None;
            self.scopes_ran_early = true;
        } else {
            panels::show(self.app, &mut child, *panel, rect);
        }
        // The body fills its frame; allocating it lets a floated panel take its full size.
        ui.allocate_rect(rect, Sense::hover());
    }

    /// The Timeline's sequence tabs, while it shows any, after the group's own tabs.
    fn group_header(&mut self, panels: &[PanelKind], active: usize, ui: &mut egui::Ui, _cx: &mut BodyCx<'_>) {
        if panels.get(active) != Some(&PanelKind::Timeline) || self.open.is_empty() {
            return;
        }
        let events = crate::sequence_tabs::show(ui, self.app, &self.open, self.active);
        // A sizing pass only measures the header: the events are the shown pass's.
        if !ui.is_sizing_pass() {
            self.seq_events.extend(events);
        }
    }

    /// The sequence tabs follow the group's own tabs, so a sequence's name reads right after "Timeline" (a review asked
    /// for it over production's tabs at the header's end); where the group's tabs need the room the sequence tabs keep
    /// at least two thirds of the line, as production capped them, and wide sequence tabs overflow within it.
    fn header_place(&self, panels: &[PanelKind], active: usize) -> HeaderPlace {
        if panels.get(active) == Some(&PanelKind::Timeline) && !self.open.is_empty() { HeaderPlace::end(2.0 / 3.0) } else { HeaderPlace::Start }
    }

    fn source_key(&self, source: &SourceKind<PanelKind>) -> Option<Arc<str>> {
        let key = match source {
            SourceKind::Tab(panel) => format!("panel.tab.{}", panel.id()),
            SourceKind::GroupBar(panel) => format!("panel.drag.{}", panel.id()),
            SourceKind::WindowGrip(panel) => format!("panel.float.{}.move", self.window_of(panel)?),
            SourceKind::WindowResize(panel, edge) => {
                let index = self.window_of(panel)?;
                if *edge == ResizeEdge::BottomRight { format!("panel.float.{index}.resize") } else { format!("panel.float.{index}.resize.{edge:?}") }
            }
            SourceKind::Divider(DividerKind::Split(path)) => format!("dock.gutter.{}", path_id(path)),
            SourceKind::Divider(DividerKind::Groups(panel)) => format!("dock.groups.{}", panel.id()),
            SourceKind::Divider(DividerKind::ColumnEdge(panel)) => format!("dock.columnEdge.{}", panel.id()),
            _ => return None,
        };
        Some(key.into())
    }

    fn menu_key(&self, panel: &PanelKind) -> Option<Arc<str>> {
        Some(format!("panel.menu.{}", panel.id()).into())
    }

    /// Production keyed the Project and Media Browser panels' own menu rows `project.menu.<row>` and
    /// `mediaBrowser.menu.<row>`, apart from the button, as production keyed them; the other panels' rows stay under the button's key.
    fn menu_rows_key(&self, panel: &PanelKind) -> Option<Arc<str>> {
        match panel {
            PanelKind::Project => Some("project.menu".into()),
            PanelKind::MediaBrowser => Some("mediaBrowser.menu".into()),
            _ => self.menu_key(panel),
        }
    }

    /// `panel.<id>`: the group showing the panel, what `ui.screenshot {panel}` and scripts find it by.
    fn panel_key(&self, panel: &PanelKind) -> Option<Arc<str>> {
        Some(format!("panel.{}", panel.id()).into())
    }

    fn panel_rows(&mut self, panel: &PanelKind) -> Vec<PanelRow> {
        let app: &FilmcraftApp = self.app;
        let mut rows = vec![PanelRow::Command("window.restoreWorkspace".into())];
        match panel {
            PanelKind::Timeline => rows.extend(self.timeline_rows()),
            PanelKind::History => rows.extend(panels::misc::history_panel_rows()),
            // Help's example monitor has its own Source menu while it shows (#5364).
            PanelKind::Source => rows.extend(panels::monitor::source_panel_rows(panels::script::visible_source(app))),
            PanelKind::LumetriColor => rows.extend(panels::lumetri::panel_rows(app)),
            PanelKind::Project => rows.extend(panels::project::panel_rows(app, panels::project::Panel::Main)),
            PanelKind::Bin(n) => rows.extend(panels::project::panel_rows(app, panels::project::Panel::Bin(*n))),
            PanelKind::MediaBrowser => rows.extend(panels::media_browser::panel_rows(app)),
            _ => {}
        }
        rows
    }

    fn show_dock_menu_command(&self, panel: &PanelKind, command: DockCommands) -> bool {
        !(*panel == PanelKind::Timeline
            && self.app.session.state.active_sequence.is_some()
            && matches!(command, DockCommands::ClosePanel | DockCommands::CloseOthers))
    }
}

/// The panels of the docked tab group holding `panel`, if that group shows one tab at a time and
/// is expanded: an accordion, a minimized group or an icon-only dock column gives `None`.
fn tab_group(layout: &Layout<PanelKind>, panel: PanelKind) -> Option<Vec<PanelKind>> {
    fn find(node: &Node<PanelKind>, panel: PanelKind) -> Option<Vec<PanelKind>> {
        match node {
            Node::Tabs { panels, .. } => panels.contains(&panel).then(|| panels.clone()),
            Node::Dock { columns, .. } => columns
                .iter()
                .filter(|column| !column.iconic)
                .flat_map(|column| column.groups.iter())
                .find(|group| !group.minimized && group.panels.contains(&panel))
                .map(|group| group.panels.clone()),
            Node::Split { first, second, .. } => find(first, panel).or_else(|| find(second, panel)),
            _ => None,
        }
    }
    layout.root.as_ref().and_then(|root| find(root, panel))
}

#[cfg(test)]
mod tests {
    use craft::behavior::dock::{Action, DockEdge, Node, SplitSize, Target};
    use craft::behavior::flow::Axis;

    use super::tab_group;
    use crate::dock::{Layout, PanelKind};

    /// The Timeline beside a dock column holding Properties and Program, that group minimized or
    /// the column collapsed to icons as asked.
    fn beside_dock(minimized: bool, iconic: bool) -> Layout {
        let group = Node::tabs(vec![PanelKind::Properties, PanelKind::Program], 0);
        let root = Node::split(Axis::X, SplitSize::Ratio(0.5), Node::tabs(vec![PanelKind::Timeline], 0), group);
        let mut layout = Layout::new(Some(root), Vec::new());
        layout.apply(Action::move_group(PanelKind::Program, Target::new_dock(DockEdge::End))).unwrap();
        if minimized {
            layout.apply(Action::set_minimized(PanelKind::Program, true)).unwrap();
        }
        if iconic {
            layout.apply(Action::set_iconic(PanelKind::Program, true)).unwrap();
        }
        layout
    }

    /// #3653: Program is fronted only from an expanded group that shows one tab at a time, so a
    /// Timeline click never expands what the user collapsed.
    #[test]
    fn program_is_fronted_only_from_an_expanded_tab_group() {
        assert_eq!(tab_group(&beside_dock(false, false), PanelKind::Program), Some(vec![PanelKind::Properties, PanelKind::Program]));
        assert_eq!(tab_group(&beside_dock(true, false), PanelKind::Program), None, "a minimized group");
        assert_eq!(tab_group(&beside_dock(false, true), PanelKind::Program), None, "an icon-only column");
        let accordion: Layout = serde_json::from_value(serde_json::json!({"root": {"Stack": {"entries": [
            {"panel": "Properties", "open": false, "height": null}, {"panel": "Program", "open": false, "height": null}]}}, "floating": []}))
        .unwrap();
        assert_eq!(tab_group(&accordion, PanelKind::Program), None, "an accordion");
    }
}
