//! History and Markers panels.

use craft::behavior::cursor::IconId;
use craft::keymap::CommandRef;
use craft::ui::dialog::{DialogResult, PromptChoice, StandardPrompt};
use craft::ui::menu::PanelRow;
use craft::ui::patterns::panels::{HistoryEvent, HistoryKey, HistoryPanel, HistoryRow};
use egui::Rect;

use crate::{FilmcraftApp, state::Tool};

const HISTORY_TOOL_COMMANDS: &[(&[&str], Tool)] = &[
    (&["timeline.move", "timeline.trim", "timeline.place", "timeline.setTrack", "trim.previous", "trim.next"], Tool::Selection),
    (&["timeline.razor", "sequence.addEdit", "sequence.addEditAllTracks", "multicam.cut"], Tool::Razor),
    (&["timeline.roll"], Tool::Rolling),
    (&["timeline.rateStretch"], Tool::RateStretch),
    (&["clip.remix"], Tool::Remix),
    (&["edit.rippleDelete", "edit.rippleDeleteHead", "sequence.closeGap", "trim.rippleNext", "trim.ripplePrevious"], Tool::Ripple),
    (&[filmcraft_engine::trim::RIPPLE_TRIM_ORIGIN], Tool::Ripple),
    (&["graphics.newText", "graphics.newVerticalText", "graphics.setText", "graphics.setCharStyle"], Tool::Type),
    (&["graphics.newRectangle"], Tool::Rectangle),
    (&["graphics.newEllipse"], Tool::Ellipse),
    (&["graphics.newShape", "graphics.newPolygon"], Tool::Pen),
];

const HISTORY_COMMANDS: &[(&[&str], IconId)] = &[
    (&["trim.applyDefaultTransition"], IconId::new("square")),
    (&["source.insert", "edit.pasteInsert"], IconId::new("insert_clip_box")),
    (&["source.overwrite", "edit.paste"], IconId::new("overwrite_clip_box")),
    (&["sequence.lift", "transcript.lift"], IconId::new("lift_clip_box")),
    (&["sequence.extract", "transcript.extract"], IconId::new("extract_clip_box")),
    (&["markers.markIn"], IconId::new("mark_in_brace")),
    (&["markers.markOut"], IconId::new("mark_out_brace")),
    (&["file.newBin", "file.newBinFromSelection", "file.newSearchBin", "project.moveToBin", "project.renameBin"], IconId::new("folder")),
    (&["file.newSequence", "file.newSequenceFromClip", "sequence.makeSubsequence"], IconId::new("sequence")),
    (&["clip.nest", "sequence.nestSequences"], IconId::new("nest")),
    (&["clip.link", "media.linkMedia", "media.relink"], IconId::new("link")),
    (&["project.delete", "edit.clear", "timeline.delete", "edit.removeUnused", "sequence.deleteTrack", "sequence.deleteTracks"], IconId::new("trash")),
    (&["file.newAdjustmentLayer"], IconId::new("adjustments")),
    (&["media.makeOffline"], IconId::new("offline")),
    (&["clip.speedDuration", "clip.frameHold", "clip.insertFrameHoldSegment"], IconId::new("stopwatch")),
];

const HISTORY_COMMAND_PREFIXES: &[(&str, IconId)] = &[
    ("timeline.nudge", IconId::new("mouse_pointer_2")),
    ("timeline.slip", IconId::new("slip")),
    ("timeline.slide", IconId::new("slide")),
    ("trim.", IconId::new("rolling_edit")),
    ("file.import", IconId::new("import")),
    ("mediaBrowser.import", IconId::new("import")),
    ("markers.", IconId::new("marker")),
    ("effects.", IconId::new("fx_large")),
    ("lumetri.", IconId::new("fx_large")),
    ("masks.", IconId::new("pen_tool")),
    ("captions.", IconId::new("captions")),
    ("transcript.createCaptions", IconId::new("captions")),
    ("mixer.", IconId::new("volume")),
    ("clipMixer.", IconId::new("volume")),
    ("essentialSound.", IconId::new("volume")),
    ("clip.volume", IconId::new("volume")),
    ("multicam.", IconId::new("camera")),
];

/// The glyph for an undoable command, with exact entries before families.
pub(crate) fn history_icon(command: Option<&str>) -> IconId {
    let Some(id) = command else { return IconId::new("square") };
    if let Some((_, tool)) = HISTORY_TOOL_COMMANDS.iter().find(|(ids, _)| ids.contains(&id)) {
        return tool.icon();
    }
    if let Some((_, icon)) = HISTORY_COMMANDS.iter().find(|(ids, _)| ids.contains(&id)) {
        return icon.clone();
    }
    HISTORY_COMMAND_PREFIXES.iter().find(|(prefix, _)| id.starts_with(prefix)).map_or_else(|| IconId::new("square"), |(_, icon)| icon.clone())
}

/// The History panel's command rows.
pub(crate) fn history_panel_rows() -> Vec<PanelRow> {
    vec![
        PanelRow::keyed("deleteRedoable", PanelRow::Command(CommandRef::new("history.deleteRedoable"))),
        PanelRow::keyed("clear", PanelRow::Command(CommandRef::new("history.clear"))),
    ]
}

/// Shows the undo and redo states.
pub fn history(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let current = app.session.history.undo.len();
    let mut rows = vec![HistoryRow::state(0, tl!("Open")).automation_key("history.row.0")];
    for (index, entry) in app.session.history.undo.iter().chain(app.session.history.redo.iter().rev()).enumerate() {
        let n = index + 1;
        rows.push(
            HistoryRow::state(n as u64, crate::i18n::t(&entry.0).to_owned())
                .icon(history_icon(entry.2.as_deref()))
                .redo(n > current)
                .automation_key(format!("history.row.{n}")),
        );
    }
    let mut child = super::padded_body(ui, rect);
    let output = HistoryPanel::new(&rows, Some(HistoryKey::State(current as u64))).can_delete(|_| false).show(&mut child);
    for event in output.events {
        if let HistoryEvent::Select(HistoryKey::State(n)) = event {
            let target = n as usize;
            for _ in target..current {
                app.session.undo();
            }
            for _ in current..target {
                app.session.redo();
            }
        }
    }
}

/// Asks before deleting redoable history when invoked without parameters.
pub fn route_history(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &serde_json::Value) -> Option<Result<serde_json::Value, String>> {
    if id != "history.deleteRedoable" || !params.as_object().is_none_or(|m| m.is_empty()) {
        return None;
    }
    if !app.session.history.can_redo() {
        return Some(Err("nothing to redo".into()));
    }
    let prompt = StandardPrompt::custom(tl!("Delete the dimmed actions after the current state? They cannot be redone."))
        .title(tl!("Delete Redoable Actions"))
        .button(PromptChoice::Proceed, tl!("OK"))
        .button(PromptChoice::Cancel, tl!("Cancel"))
        .automation_key("history.deleteRedoable")
        // Production asked in a plain egui window like its form dialogs (title band, Cancel then OK at the start), not
        // in one of its message boxes.
        .look(craft::ui::dialog::PromptLook::Dialog)
        .instance("history.deleteRedoable");
    // Another prompt open (the Clip Mismatch Warning, of the same type) is no reason to refuse: only this prompt's
    // own instance already open is.
    let host = super::dialogs::host(ctx);
    let open = app.history_prompt.filter(|id| host.with(|h| h.get_by_id::<StandardPrompt>(*id).is_some()));
    app.history_prompt = Some(open.unwrap_or_else(|| host.with(|h| h.open(prompt))));
    Some(Ok(serde_json::json!({"dialog": "deleteRedoable"})))
}

/// Applies the answer to the delete-redoable confirmation.
pub fn history_dialogs(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(id) = app.history_prompt else { return };
    let host = super::dialogs::host(ctx);
    if !app.session.history.can_redo() {
        host.with(|h| {
            h.cancel_by_id(ctx, id);
        });
    }
    if let Some(answer) = host.with(|h| h.take_by_id::<StandardPrompt>(id)) {
        app.history_prompt = None;
        if app.session.history.can_redo()
            && matches!(answer, DialogResult::Ok(answer) if answer.choice == PromptChoice::Proceed)
            && let Err(error) = app.session.execute("history.deleteRedoable", serde_json::json!({}))
        {
            app.ui.status = error.to_string();
        }
    }
}

/// Shows the markers panel.
pub fn markers(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    super::markers_panel::show(app, ui, rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A renamed command must not silently lose its History glyph.
    #[test]
    fn history_icon_lists_name_real_commands() {
        let specs = filmcraft_engine::commands::command_specs();
        let ids = HISTORY_TOOL_COMMANDS.iter().flat_map(|(ids, _)| ids.iter()).chain(HISTORY_COMMANDS.iter().flat_map(|(ids, _)| ids.iter()));
        for id in ids.filter(|id| **id != filmcraft_engine::trim::RIPPLE_TRIM_ORIGIN) {
            assert!(filmcraft_engine::commands::find(id).is_some(), "{id} is not a command");
        }
        for (prefix, _) in HISTORY_COMMAND_PREFIXES {
            assert!(specs.iter().any(|c| c.id.starts_with(prefix)), "no command starts with {prefix}");
        }
    }
}
