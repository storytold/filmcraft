//! The jobs the Progress panel, the status bar and the Export page show.

use filmcraft_engine::Job;

use crate::FilmcraftApp;

/// Where a job stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobPhase {
    /// It runs.
    Running,
    /// It finished.
    Done,
    /// It was cancelled: the flag `cancel` sets decides, never the message text.
    Cancelled,
    /// It failed, with the reason.
    Failed(String),
}

/// One `session.jobs` entry as the panels show it.
#[derive(Clone, Debug)]
pub struct JobView {
    /// The job's id.
    pub id: u64,
    /// The job's label.
    pub label: String,
    /// How far it is, when it can tell.
    pub fraction: Option<f32>,
    /// The running status text: `{pct} % ({done} / {total})` or `{pct} % {status}`, plus the time
    /// left.
    pub detail: String,
    /// Where it stands.
    pub phase: JobPhase,
}

/// Every `session.jobs` entry as a view. It reads `progress.eta()` every frame and samples the
/// text once a second per job.
pub fn job_views(app: &mut FilmcraftApp) -> Vec<JobView> {
    let _ = app;
    todo!("ex.A1")
}

/// The views as the render queue's `Jobs` items; `detail` goes to `RenderStatus::working`.
pub fn render_items(views: &[JobView]) -> Vec<craft::timeline::ui::RenderQueueItem> {
    let _ = views;
    todo!("ex.A1")
}

/// The running export job, if any.
pub fn running_export(app: &FilmcraftApp) -> Option<&Job> {
    let _ = app;
    todo!("ex.A1")
}

/// Cancels a job.
pub fn cancel(job: &Job) {
    let _ = job;
    todo!("ex.A1")
}
