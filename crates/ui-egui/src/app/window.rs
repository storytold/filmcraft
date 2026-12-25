use super::*;

impl FilmcraftApp {
    fn workspaces_path(&self) -> Option<std::path::PathBuf> {
        self.session.prefs_path.as_ref().and_then(|p| p.parent()).map(|d| d.join(dock::WORKSPACES_FILE))
    }

    /// Bring the dock's live workspace (`dock_live`) to the layout in `ui.dock`, so the set's edits
    /// take the arrangement in use. A layout already equal is left alone: replacing it would start a
    /// new generation.
    pub(crate) fn sync_live(&mut self) {
        if self.dock_live.layout() != &self.ui.dock {
            let live = std::sync::Arc::make_mut(&mut self.dock_live);
            live.replace(dock::Workspace::new(self.ui.dock.clone()));
        }
    }

    /// Show the current workspace of the set: its name and the layout it shows (its edit, else its
    /// saved layout). Focus and a maximized panel belong to the layout that went.
    pub(crate) fn show_current_workspace(&mut self) {
        if let Some(named) = self.workspaces.current() {
            self.ui.workspace = named.name.clone();
        }
        if let Some(layout) = self.workspaces.layout() {
            self.ui.dock = layout.layout().clone();
        }
        self.dock_focus = None;
        self.dock_focus_pass = None;
        self.dock_raise = None;
        self.dock_raise_pass = None;
        self.ui.keys.unmaximize();
    }

    /// Keep the layout in use as the one to reopen with (`workspaces.json` ▸ `last`), so panel
    /// changes made without Save Changes to this Workspace survive a restart (#2421). Called when
    /// the app closes; a layout that does not validate writes nothing.
    pub fn remember_layout(&mut self) {
        // closed before the first frame brought the workspace back: `ui` still holds the defaults
        if !self.workspace_restored {
            return;
        }
        self.sync_live();
        let live = &*self.dock_live;
        if live.validate().is_err() {
            return;
        }
        // the layout in use is the current workspace's edit: `WorkspacePrefs::from_set` saves it as `last`;
        // a current workspace that names none (an edited or damaged file) has no edit to keep, and the
        // remembered layout stays as saved
        let Some(id) = self.workspaces.current().map(|w| w.id.clone()) else { return };
        self.workspaces.edited.insert(id, live.clone());
        if let Err(e) = self.set_workspaces() {
            log::warn!("{e}");
        }
    }

    /// Return the current workspace `workspace` to its saved layout (Reset to Saved Layout): the
    /// layout remembered for it goes too, so the saved layout is the one to reopen with until the app
    /// closes again. Another workspace is left alone.
    pub fn forget_remembered_layout(&mut self, workspace: &str) -> Result<(), String> {
        if self.workspaces.current().is_none_or(|w| w.name != workspace) {
            return Ok(());
        }
        self.sync_live();
        let live = std::sync::Arc::make_mut(&mut self.dock_live);
        self.workspaces.reset(live).map_err(|_| format!("unknown workspace `{workspace}`"))?;
        self.show_current_workspace();
        self.set_workspaces()
    }

    /// At launch, after the workspace in use came back: its remembered layout, when the one
    /// remembered belongs to it (a layout of another workspace leaves the saved layout in place).
    pub(crate) fn restore_remembered_layout(&mut self, workspace: &str) {
        if self.workspaces.current().is_some_and(|w| w.name == workspace)
            && let Some(layout) = self.workspaces.layout()
        {
            self.ui.dock = layout.layout().clone();
        }
    }

    /// Write the workspaces to the data directory.
    pub fn set_workspaces(&mut self) -> Result<(), String> {
        let mut prefs = dock::WorkspacePrefs::from_set(&self.workspaces);
        if prefs.last.is_none() && self.workspaces.current().is_none() {
            prefs.last = self.unrestored_layout.clone();
        }
        match self.workspaces_path() {
            Some(p) => {
                // the set holds only the entries this version reads; the others stay in the file
                prefs.keep_unreadable(&dock::WorkspacePrefs::load(&p));
                prefs.save(&p).map_err(|e| format!("saving workspaces: {e}"))
            }
            None => Ok(()),
        }
    }

    pub fn set_workspace(&mut self, name: &str) {
        let Some(id) = dock::workspace_id(&self.workspaces, name) else {
            self.ui.status = format!("unknown workspace `{name}`");
            return;
        };
        let switched = self.workspaces.current != id;
        if switched {
            // another workspace leaves Help's practice, as leaving the panel does
            self.ui.script.leave_practice();
        }
        self.sync_live();
        let live = std::sync::Arc::make_mut(&mut self.dock_live);
        if self.workspaces.select(&id, live).is_err() {
            self.ui.status = format!("unknown workspace `{name}`");
            return;
        }
        self.show_current_workspace();
        if switched && let Err(e) = self.set_workspaces() {
            self.ui.status = e;
        }
    }

    /// Brings `p` forward and focuses it. A frame widened over it is restored.
    pub fn show_panel(&mut self, p: PanelKind) {
        self.bring_panel_forward(p);
        self.uncover_panel(p);
    }

    /// Ends a width maximize that hides `p`.
    pub(crate) fn uncover_panel(&mut self, p: PanelKind) {
        // a frame maximized across the width hides only the panels beside it
        if self.ui.keys.maximized_width && self.ui.keys.maximized.is_some_and(|wide| self.ui.dock.panels_beside(wide).contains(&p)) {
            self.ui.keys.unmaximize();
            // the panels move, as on a restore by command: the focus stays with the panel asked for
            let ctx = self.egui_ctx.clone();
            self.note_layout_moved(&ctx);
        }
    }

    /// [`Self::show_panel`] that leaves a widened frame as it is, for a cue of the Source monitor.
    pub(crate) fn bring_panel_forward(&mut self, p: PanelKind) {
        // closed while floating: it floats again where it was (#1985); taken before the Timeline's
        // own restore below docks it
        let open = self.ui.dock.contains(&p);
        let refloat = match self.ui.closed_floating.iter().position(|(k, _)| *k == p) {
            Some(i) if !open => Some(self.ui.closed_floating.remove(i).1),
            _ => None,
        };
        // a bin panel opens as a window of its own
        let refloat = refloat.or_else(|| (matches!(p, PanelKind::Bin(_)) && !open).then_some(dock::BIN_WINDOW));
        if p == PanelKind::Timeline {
            self.ui.dock.restore_timeline();
        }
        if !self.ui.dock.contains(&p) {
            let near = match p {
                // a side panel beside Properties (or Essential Sound), never over the Program monitor
                PanelKind::TextToSpeech => [PanelKind::Properties, PanelKind::EssentialSound, PanelKind::EssentialGraphics]
                    .into_iter()
                    .find(|k| self.ui.dock.contains(k))
                    .unwrap_or(PanelKind::Program),
                PanelKind::LumetriColor | PanelKind::EssentialGraphics | PanelKind::EssentialSound | PanelKind::Properties => PanelKind::Program,
                PanelKind::Source
                | PanelKind::EffectControls
                | PanelKind::AudioClipMixer
                | PanelKind::Metadata
                | PanelKind::LumetriScopes
                | PanelKind::AudioTrackMixer
                | PanelKind::Text
                | PanelKind::Script
                | PanelKind::ReferenceMonitor
                | PanelKind::Timecode => PanelKind::Source,
                _ => PanelKind::Project,
            };
            self.ui.dock.open_near(p, near);
        }
        if let Some(rect) = refloat.filter(|r| r.iter().all(|v| v.is_finite())) {
            let rect = [rect[0], rect[1], rect[2].max(160.0), rect[3].max(120.0)];
            if let Err(e) = self.apply_dock(craft::behavior::dock::Action::float(p, dock::rect_of(rect))) {
                // refused (it is the only docked panel left): it stays docked, and its floating
                // place is kept rather than lost
                log::warn!("could not float {} again: {e}", p.id());
                self.ui.closed_floating.push((p, rect));
            }
        }
        let _ = self.apply_dock(craft::behavior::dock::Action::activate(p));
        self.ui.focused = p;
    }

    /// Reveal in Project: bring the Project panel forward, showing the bin that holds `item` with
    /// the search cleared, so the item is selected and on show.
    pub(crate) fn reveal_in_project(&mut self, item: filmcraft_project::ItemId) {
        // the bins on the way down to the item (bounded: a project file can nest bins arbitrarily deep)
        fn path(b: &filmcraft_project::Bin, item: filmcraft_project::ItemId, depth: usize, out: &mut Vec<u64>) -> bool {
            if depth > 256 {
                return false;
            }
            for c in &b.children {
                match c {
                    filmcraft_project::BinEntry::Item(i) if *i == item => return true,
                    filmcraft_project::BinEntry::Bin(inner) => {
                        out.push(inner.id.0);
                        if path(inner, item, depth + 1, out) {
                            return true;
                        }
                        out.pop();
                    }
                    _ => {}
                }
            }
            false
        }
        let mut bins = Vec::new();
        let found = path(&self.session.project.root, item, 0, &mut bins);
        self.session.state.project_selection = vec![item];
        // the list opens the bins on the way down; the icon views go into the bin that holds the item
        let list = self.session.prefs.project_panel.view.mode == filmcraft_engine::project_panel::ViewMode::List;
        use crate::panels::project::ProjectKey;
        // the project's own tab shows the item (an open bin tab would keep it out of view), and the
        // item alone is selected: a bin selected before would come back beside it
        self.ui.project_panel.active_tab = None;
        self.ui.project_panel.selected_bin = None;
        let main = &mut self.ui.project_panel.main;
        if list {
            // the list starts from the project's top, so the rows reach a bin beside the one shown
            main.shown = None;
            for bin in bins {
                main.expanded.set(&ProjectKey::Bin(bin), true);
            }
        } else {
            main.shown = if found { bins.last().copied().map(ProjectKey::Bin) } else { None };
        }
        main.search.clear();
        // the item's row may be below or above what the panel shows: it scrolls there (#4760)
        self.ui.project_panel.reveal = found.then_some(item.0);
        self.show_panel(PanelKind::Project);
    }
}
