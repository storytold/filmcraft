//! Document-local selection and editing state. Project commands own persisted edits.

use std::sync::Arc;

use super::{ScriptDocument, ScriptLine, ScriptTake, ScriptUi};

impl ScriptUi {
    /// A new project can reuse the same item IDs. Its edits and take links need a fresh owner.
    /// The tabs open when the project was saved (`view`) come back with it.
    pub(crate) fn sync_project(&mut self, project: &Arc<()>, view: &filmcraft_project::ScriptTabsView) {
        if let Some(previous) = &self.project {
            if Arc::ptr_eq(previous, project) {
                return;
            }
            self.tabs.clear();
            self.reset_document(None);
            self.section_clipboard = None;
        }
        if !view.open.is_empty() {
            self.tabs = view.open.iter().map(|id| super::tabs::ScriptTab { item: id.map(|id| id.0), ..Default::default() }).collect();
            self.item = view.active.map(|id| id.0);
        }
        self.project = Some(project.clone());
    }

    /// IDs belong to one script. Retain view preferences and the cross-script clipboard,
    /// but never carry an edit or replacement confirmation into another document. The content
    /// version keeps counting, so another script never shows under the version of the last one;
    /// the open review prompt's id stays only so the panel cancels it, as nothing is pending.
    /// The document gets a tab when it has none; each tab keeps its row selection and take scroll while another shows.
    pub(crate) fn open_document(&mut self, item: Option<u64>) {
        self.ensure_tab(item);
        if self.item == item && !self.practicing {
            return;
        }
        self.reset_document(item);
    }

    /// Shows `item` with a fresh document-local state, leaving Help's practice when it was shown.
    pub(super) fn reset_document(&mut self, item: Option<u64>) {
        let mut previous = std::mem::take(self);
        if let Some(tab) = previous.tabs.iter_mut().find(|tab| tab.item.is_some() && tab.item == previous.item) {
            tab.selected_lines = previous.selected_lines;
            tab.take_scroll = previous.take_scroll;
            tab.rows_scroll = previous.rows_scroll;
        }
        let tab = previous.tabs.iter().find(|tab| item.is_some() && tab.item == item);
        *self = Self {
            item,
            selected_lines: tab.and_then(|tab| tab.selected_lines),
            take_scroll: tab.map_or(0.0, |tab| tab.take_scroll),
            rows_scroll: tab.map_or(0.0, |tab| tab.rows_scroll),
            tabs: previous.tabs,
            project: previous.project,
            // `open_document` has no `Context` to cancel the prompt by id; it keeps the id and
            // `rebind_answer` cancels a prompt whose rebind is no longer pending.
            rebind_prompt: previous.rebind_prompt,
            shown_revision: previous.shown_revision,
            shown_pass: previous.shown_pass,
            paint_color: previous.paint_color,
            section_clipboard: previous.section_clipboard,
            text_column_width: previous.text_column_width,
            text_inset: previous.text_inset,
            font_size: previous.font_size,
            row_spacing: previous.row_spacing,
            thumbnail_width: previous.thumbnail_width,
            candle_width: previous.candle_width,
            candle_distance: previous.candle_distance,
            show_row_colors: previous.show_row_colors,
            show_line_numbers: previous.show_line_numbers,
            keep_thumbnails_visible: previous.keep_thumbnails_visible,
            hide_page_numbers: previous.hide_page_numbers,
            show_page_controls: previous.show_page_controls,
            prompter_text_size: previous.prompter_text_size,
            prompter_line_spacing: previous.prompter_line_spacing,
            prompter_show_roles: previous.prompter_show_roles,
            search: previous.search,
            ..Self::default()
        };
    }

    pub(crate) fn is_practicing(&self) -> bool {
        self.practicing
    }

    /// Whether the panel drew in the pass `pass`.
    pub(crate) fn shown_in(&self, pass: u64) -> bool {
        self.shown_pass == pass
    }

    /// Leaves Help's practice: its edits and marks are dropped, and the next visit starts afresh.
    pub(crate) fn leave_practice(&mut self) {
        if self.practicing {
            self.reset_document(None);
        }
    }

    pub(super) fn clear_object_selection(&mut self) {
        self.selected_mark = None;
        self.selected_take = None;
        self.selected_slate = None;
        self.selected_thumbnail = None;
        self.selected_section_slates.clear();
    }
}

pub(super) fn selected_range(doc: &ScriptDocument, pair: Option<(u64, u64)>) -> Option<(usize, usize)> {
    let (a, b) = pair?;
    let a = doc.lines.iter().position(|line| line.id.0 == a)?;
    let b = doc.lines.iter().position(|line| line.id.0 == b)?;
    Some((a.min(b), a.max(b)))
}

pub(super) fn take_by_id(doc: &ScriptDocument, id: Option<u64>) -> Option<&ScriptTake> {
    let id = id?;
    doc.slates.iter().flat_map(|slate| &slate.takes).find(|take| take.id.0 == id)
}

pub(super) fn current_line<'a>(doc: &'a ScriptDocument, state: &ScriptUi) -> Option<&'a ScriptLine> {
    let id = state.selected_lines?.1;
    doc.lines.iter().find(|line| line.id.0 == id)
}

pub(super) fn select_line(state: &mut ScriptUi, line: &ScriptLine, extend: bool) {
    state.selected_mark = None;
    if state.selected_lines.is_none_or(|pair| pair.1 != line.id.0) {
        state.edit_scene = None;
        state.edit_page = None;
    }
    state.selected_lines = Some(if extend { (state.selected_lines.map_or(line.id.0, |pair| pair.0), line.id.0) } else { (line.id.0, line.id.0) });
    if state.label_line != Some(line.id.0) {
        state.label_line = Some(line.id.0);
        state.scene_text = line.scene.clone().unwrap_or_default();
        state.page_text = line.page.clone().unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each script keeps where its rows were scrolled to while another script's tab shows.
    #[test]
    fn each_tab_keeps_its_row_scroll() {
        let mut state = ScriptUi::default();
        state.open_document(Some(1));
        state.rows_scroll = 240.0;
        state.open_document(Some(2));
        assert_eq!(state.rows_scroll, 0.0, "a script opened for the first time starts at the top");
        state.rows_scroll = 80.0;
        state.open_document(Some(1));
        assert_eq!(state.rows_scroll, 240.0);
        state.open_document(Some(2));
        assert_eq!(state.rows_scroll, 80.0);
    }

    #[test]
    fn script_selection_and_linked_clipboard_belong_to_the_current_project() {
        let first = Arc::new(());
        let second = Arc::new(());
        let mut state = ScriptUi::default();
        state.sync_project(&first, &Default::default());
        state.open_document(Some(1));
        state.selected_take = Some(2);
        state.section_clipboard = Some(serde_json::json!({"lines":[],"slates":[]}));
        state.sync_project(&first, &Default::default());
        assert_eq!(state.selected_take, Some(2));
        assert!(state.section_clipboard.is_some());
        state.sync_project(&second, &Default::default());
        state.open_document(Some(1));
        assert_eq!(state.selected_take, None);
        assert!(state.section_clipboard.is_none());
    }
}
