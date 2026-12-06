use std::sync::Arc;

use filmcraft_engine::{Session, UndoMark};
use filmcraft_project::{ItemId, Project};
/// A pending import can undo only its own edit. A failed action can restore that same
/// snapshot, and an intervening edit can leave the length of a full undo stack unchanged.
#[derive(Clone)]
pub(super) struct PendingImport {
    document_epoch: u64,
    items: Vec<u64>,
    history_epoch: u64,
    mark: UndoMark,
    project: Arc<Project>,
    _background_edits: Arc<()>,
}

impl PendingImport {
    pub(super) fn new(session: &mut Session, items: Vec<u64>) -> Self {
        Self {
            document_epoch: session.document_epoch,
            history_epoch: session.history_epoch,
            items,
            mark: session.undo_mark(),
            project: session.project.clone(),
            _background_edits: session.hold_background_edits(),
        }
    }

    pub(super) fn belongs_to(&self, session: &Session) -> bool {
        self.document_epoch == session.document_epoch
    }

    pub(super) fn accepted_by(&self, session: &Session, dragged: &[ItemId]) -> bool {
        self.belongs_to(session) && self.items.iter().all(|id| dragged.contains(&ItemId(*id)))
    }

    pub(super) fn finish(self, session: &mut Session, landed: bool) -> bool {
        if landed
            || !self.belongs_to(session)
            || session.history_epoch != self.history_epoch
            || session.undo_mark() != self.mark
            || !Arc::ptr_eq(&session.project, &self.project)
            || !self.items.iter().all(|i| session.project.item(ItemId(*i)).is_some())
            || session.undo().is_none()
        {
            return false;
        }
        // This provisional import was canceled rather than undone by the user.
        session.history.redo.pop();
        session.sync_persistence();
        session.previews.live.publish_project(session.project.clone());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn wave(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("fc-pending-import-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.wav");
        std::fs::write(&path, filmcraft_engine::previews::write_wav_f32(&[0.0; 9600], 48_000)).unwrap();
        (dir, path)
    }

    fn import(session: &mut Session, paths: &[&std::path::Path]) -> PendingImport {
        let before = session.undo_mark();
        let result = session.execute("mediaBrowser.import", json!({"paths": paths, "includeProjects": false, "singleUndo": true})).unwrap();
        let items: Vec<_> = result["items"].as_array().unwrap().iter().map(|id| id.as_u64().unwrap()).collect();
        assert!(!items.is_empty(), "the drag really imported media");
        assert_ne!(session.undo_mark(), before);
        PendingImport::new(session, items)
    }

    #[test]
    fn stale_pending_import_cannot_undo_a_replacement_document_edit() {
        let (dir, path) = wave("replacement");
        let mut session = Session::default();
        let pending = import(&mut session, &[&path]);
        let imported: Vec<_> = session.project.items.keys().copied().collect();
        let mut replacement = Session::default();
        replacement.project = session.project.clone();
        replacement.state = session.state.clone();
        let project_path = dir.join("B browser.fcproj");
        replacement.execute("file.saveAs", json!({"path": project_path})).unwrap();
        let epoch = session.document_epoch;
        session.execute("file.open", json!({"path": project_path})).unwrap();
        assert_ne!(session.document_epoch, epoch);
        session.execute("file.newBin", json!({"name": "B work must survive cleanup"})).unwrap();
        assert!(imported.iter().all(|id| session.project.item(*id).is_some()), "B reuses the imported IDs");
        let before = session.project.clone();
        let history = (session.history.undo.len(), session.history.redo.len());
        // A release over the Media Browser is not an accepted target, independently of the
        // shared cancellation latch. Run the same deferred cleanup that show() consumes.
        assert!(!pending.finish(&mut session, false), "a stale import must leave Escape available to the current gesture");
        assert_eq!(session.project, before, "stale MediaBrowser import cleanup undid B edit");
        assert_eq!((session.history.undo.len(), session.history.redo.len()), history);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellation_at_a_full_undo_limit_preserves_the_intervening_edit() {
        let (dir, path) = wave("full-history");
        let mut session = Session::default();
        session.history.limit = 1;
        let pending = import(&mut session, &[&path]);
        session.execute("file.newBin", json!({"name": "Keep this edit"})).unwrap();
        assert_eq!(session.history.undo.len(), 1);
        let before = session.project.clone();
        pending.finish(&mut session, false);
        assert_eq!(session.project, before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn same_document_cancellation_undoes_only_its_own_import() {
        let (dir, path) = wave("same-document");
        let mut session = Session::default();
        session.start_autosave(filmcraft_engine::autosave::AutosaveConfig::new(dir.join("autosave"))).unwrap();
        session.execute("file.newBin", json!({"name": "earlier work"})).unwrap();
        let before = session.project.clone();
        let history = session.history.undo.len();
        let second = dir.join("second.wav");
        std::fs::copy(&path, &second).unwrap();
        let pending = import(&mut session, &[&path, &second]);
        assert_eq!(session.project.items.len(), before.items.len() + 2);
        assert_eq!(session.history.undo.len(), history + 1);
        assert!(pending.finish(&mut session, false));
        assert_eq!(session.project, before, "the canceled import is removed but earlier work stays");
        assert_eq!(session.history.undo.len(), history);
        assert_eq!(session.persistence.as_ref().unwrap().flush().unwrap(), Some(session.revision));
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }
}
