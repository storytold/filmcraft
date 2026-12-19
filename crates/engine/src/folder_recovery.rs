//! Only the editor's already-open folder is a recovery source.
use crate::{EngineError, Result, Session};
use filmcraft_format::project_folder as storage;
use filmcraft_project::{BinEntry, ItemId};
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::Ordering};

fn error(e: impl ToString) -> EngineError {
    EngineError::Other(e.to_string())
}
pub(crate) fn available(s: &Session) -> std::result::Result<(), String> {
    s.folder.as_ref().map(|_| ()).ok_or_else(|| "open a local project folder first".into())
}
fn revision(p: &Value) -> Result<&str> {
    p["revision"].as_str().ok_or_else(|| error("choose a saved revision"))
}

impl Session {
    fn recovery_source(&self) -> Result<(&Path, &str)> {
        let snapshot = &self.folder.as_ref().ok_or_else(|| error("open a local project folder first"))?.snapshot;
        Ok((snapshot.directory().map_err(error)?, snapshot.revision()))
    }
    pub(crate) fn recovery_versions(&mut self, p: &Value) -> Result<Value> {
        let before = p.get("before").map(|n| n.as_u64().ok_or_else(|| error("expected a save number"))).transpose()?;
        storage::recovery_versions(self.recovery_source()?.0, before).map_err(error)
    }
    pub(crate) fn recovery_sequences(&mut self, p: &Value) -> Result<Value> {
        Ok(json!({"sequences":storage::historical_sequences(self.recovery_source()?.0,revision(p)?).map_err(error)?}))
    }
    pub(crate) fn restore_sequence_copy(&mut self, p: &Value) -> Result<Value> {
        let source = ItemId(p["sequence"].as_u64().ok_or_else(|| error("choose a sequence"))?);
        let folder = self.folder.as_ref().ok_or_else(|| error("open a local project folder first"))?;
        let (dir, head) = self.recovery_source()?;
        let mut cut = storage::editor_cut(dir, head, revision(p)?, source.0, &folder.project, &self.project).map_err(error)?;
        let item = cut.items.remove(&source).ok_or_else(|| error("missing saved sequence"))?;
        let first = self.project.next_id.max(cut.next_id).max(folder.project.next_id);
        let created = self.project.next_created();
        let (copy, next) = storage::recovered_item(item, first, created).map_err(error)?;
        let id = copy.id;
        folder.snapshot.while_current(|| Ok(())).map_err(error)?;
        self.edit("Restore Sequence as Copy", move |project, _| {
            let bin = project.root.parent_of(source).unwrap_or(project.root.id);
            project.root.find_bin_mut(bin).ok_or_else(|| error("missing destination bin"))?.children.push(BinEntry::Item(id));
            project.next_id = next;
            project.items.insert(id, copy);
            if let Some(t) = cut.transcripts.remove(&source) {
                project.transcripts.insert(id, t);
            }
            if let Some(n) = cut.narrations.remove(&source) {
                project.narrations.insert(id, n);
            }
            if let Some(g) = cut.source_graphics.remove(&source) {
                project.source_graphics.insert(id, g);
            }
            Ok(json!({"item":id,"bin":bin}))
        })
    }
    pub(crate) fn recovery_retention(&mut self, _: &Value) -> Result<Value> {
        Ok(json!(storage::retention_policy(self.recovery_source()?.0).map_err(error)?))
    }
    pub(crate) fn configure_retention(&mut self, p: &Value) -> Result<Value> {
        let (dir, head) = self.recovery_source()?;
        let previous = serde_json::from_value(p["previous"].clone()).map_err(error)?;
        let policy = serde_json::from_value(p["policy"].clone()).map_err(error)?;
        storage::configure_retention(dir, head, previous, policy).map_err(error)?;
        Ok(json!(policy))
    }
    /// Take a read-only snapshot of the request so the desktop can scan large histories off the UI thread.
    pub fn backup_preview_task(&self) -> Result<impl FnOnce() -> Result<Value> + Send + 'static + use<>> {
        let (dir, head) = self.recovery_source()?;
        let (dir, head) = (dir.to_owned(), head.to_owned());
        Ok(move || match storage::preview_cleanup(&dir, &head).map_err(error)? {
            Some((versions, records, token)) => Ok(json!({"versions":versions,"records":records,"confirmation":token})),
            None => Ok(json!({"versions":0,"records":0})),
        })
    }
    pub(crate) fn preview_cleanup(&mut self, _: &Value) -> Result<Value> {
        self.backup_preview_task()?()
    }
    pub(crate) fn clean_up_backups(&mut self, p: &Value) -> Result<Value> {
        let token = p["confirmation"].as_str().filter(|s| s.len() == 64).ok_or_else(|| error("preview cleanup first"))?.to_owned();
        let dir = self.recovery_source()?.0.to_owned();
        let id = self.next_job_id();
        let job = crate::Job::new(id, "Clean up bin backups".into(), crate::JobKind::Other);
        let worker = job.clone();
        let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), move || run_cleanup(&worker, &dir, &token));
        std::thread::Builder::new().name("filmcraft-backup-cleanup".into()).spawn(run).map_err(error)?;
        self.jobs.push(job);
        Ok(json!({"job":id}))
    }
}

fn run_cleanup(job: &crate::Job, dir: &Path, token: &str) {
    let progress = &job.progress;
    let (status, outcome) = match storage::clean_up_confirmed(dir, token, &progress.cancel) {
        Ok(storage::CleanupOutcome::Completed(n)) => (format!("Removed {n} unused backup records"), Ok(Default::default())),
        Ok(storage::CleanupOutcome::Cancelled) => ("Cancelled".to_owned(), Err("cancelled".to_owned())),
        Err(e) => {
            let message = e.to_string();
            *progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(message.clone());
            (message.clone(), Err(message))
        }
    };
    *progress.status.lock().unwrap_or_else(|x| x.into_inner()) = status;
    *job.result.lock().unwrap_or_else(|x| x.into_inner()) = Some(outcome);
    progress.finished.store(true, Ordering::Release);
}

#[cfg(test)]
mod tests;
