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
    /// It was cancelled: the user asked (`cancel` set the flag) and the job ended on that request
    /// ([`CANCELLED`]). A job that failed on its own after the request (an internal error) failed.
    Cancelled,
    /// It failed, with the reason.
    Failed(String),
}

/// The result a job ends with when it stopped on a cancel request: the engine's cancellation
/// outcome (an export's `Error::Cancelled`, previews, proxies, the Project Manager), which the
/// export queue classifies by too.
pub const CANCELLED: &str = "cancelled";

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
    use std::sync::atomic::Ordering::Relaxed;
    let now = app.now();
    app.session
        .jobs
        .iter()
        .map(|job| {
            let progress = &job.progress;
            let eta = progress.eta();
            let done = progress.done.load(Relaxed);
            let total = progress.total.load(Relaxed);
            let fraction = (total != 0).then(|| progress.fraction());
            let phase = match &*job.result.lock().unwrap_or_else(|e| e.into_inner()) {
                None => JobPhase::Running,
                Some(Ok(_)) => JobPhase::Done,
                Some(Err(e)) if e == CANCELLED && progress.cancel.load(Relaxed) => JobPhase::Cancelled,
                Some(Err(e)) => JobPhase::Failed(e.clone()),
            };
            let detail = match &phase {
                JobPhase::Running => {
                    let status = progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    // from the counts read above, so the share and the counts are one reading
                    let pct = if total == 0 { 0.0 } else { done as f64 / total as f64 * 100.0 };
                    let left = eta.map(crate::panels::left_text).unwrap_or_default();
                    let text = if status.is_empty() { format!("{pct:.0} %  ({done} / {total}){left}") } else { format!("{pct:.0} %  {status}{left}") };
                    app.steady_texts.sample::<String>(&format!("job.{}", job.id), now, || text)
                }
                JobPhase::Done => tl!("Done").to_string(),
                JobPhase::Cancelled => tl!("Cancelled").to_string(),
                JobPhase::Failed(e) => tlf!("Failed: {e}", e),
            };
            JobView { id: job.id, label: crate::i18n::t(&job.label).to_owned(), fraction, detail, phase }
        })
        .collect()
}

/// The views as the render queue's `Jobs` items; `detail` goes to `RenderStatus::working`.
pub fn render_items(views: &[JobView]) -> Vec<craft::timeline::ui::RenderQueueItem> {
    use craft::timeline::ui::{RenderItemId, RenderQueueItem, RenderStatus};
    views
        .iter()
        .rev()
        .map(|view| {
            let status = match &view.phase {
                JobPhase::Running => RenderStatus::working(view.fraction, &view.detail),
                JobPhase::Done => RenderStatus::Done,
                // A job that stopped short keeps the share it reached.
                JobPhase::Cancelled => RenderStatus::cancelled(view.fraction),
                JobPhase::Failed(message) => RenderStatus::failed(message.clone(), view.fraction),
            };
            RenderQueueItem::new(RenderItemId::new(view.id), &view.label, "", "", status)
        })
        .collect()
}

/// The running export job, if any.
pub fn running_export(app: &FilmcraftApp) -> Option<&Job> {
    app.session.jobs.iter().find(|job| {
        matches!(job.kind, filmcraft_engine::JobKind::Export | filmcraft_engine::JobKind::QuickExport)
            && !job.progress.finished.load(std::sync::atomic::Ordering::Relaxed)
    })
}

/// Whether an export has finished its file but not reported its result yet, or the queue has not
/// taken that result yet: it may have come just after the queue looked.
pub fn export_settling(session: &filmcraft_engine::Session) -> bool {
    use filmcraft_engine::{JobKind, export_tools::QueueStatus};
    let encodes = |id| session.export_queue.items.iter().any(|item| item.status == QueueStatus::Encoding && item.job == Some(id));
    session.jobs.iter().any(|job| {
        // the result is read once: one that comes between two looks would be missed by both
        if job.result.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            encodes(job.id)
        } else {
            matches!(job.kind, JobKind::Export | JobKind::QuickExport | JobKind::Queue) && job.progress.finished.load(std::sync::atomic::Ordering::Relaxed)
        }
    })
}

/// Cancels a job.
pub fn cancel(job: &Job) {
    job.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::JobKind;
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn a_finished_job_is_cancelled_only_when_it_stopped_on_a_cancel_request() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        for id in 0..6 {
            app.session.jobs.push(Job::new(id, "Job".into(), JobKind::Other));
        }
        *app.session.jobs[0].result.lock().unwrap() = Some(Err("cancel was mentioned".into()));
        *app.session.jobs[1].result.lock().unwrap() = Some(Err(CANCELLED.into()));
        app.session.jobs[1].progress.cancel.store(true, Relaxed);
        *app.session.jobs[2].result.lock().unwrap() = Some(Ok(Default::default()));
        // the worker failed on its own after Cancel was pressed: its error stays visible
        *app.session.jobs[4].result.lock().unwrap() = Some(Err("internal error (see the crash log); the job was stopped".into()));
        app.session.jobs[4].progress.cancel.store(true, Relaxed);
        // the cancellation outcome without a request is no cancel of the user's
        *app.session.jobs[5].result.lock().unwrap() = Some(Err(CANCELLED.into()));
        let views = job_views(&mut app);
        assert!(matches!(&views[0].phase, JobPhase::Failed(message) if message.contains("cancel")));
        assert_eq!(views[1].phase, JobPhase::Cancelled);
        assert_eq!(views[2].phase, JobPhase::Done);
        assert_eq!(views[3].phase, JobPhase::Running);
        assert!(matches!(&views[4].phase, JobPhase::Failed(message) if message.contains("internal error")), "{:?}", views[4].phase);
        assert!(matches!(&views[5].phase, JobPhase::Failed(_)), "{:?}", views[5].phase);
    }

    /// An export settles from its file's end until the queue has taken its result.
    #[test]
    fn an_export_settles_until_the_queue_has_its_result() {
        use filmcraft_engine::export_tools::QueueStatus;
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.newBarsAndTone", serde_json::json!({"name": "Bars", "width": 64, "height": 36, "seconds": 0.25})).unwrap();
        s.execute("file.newSequence", serde_json::json!({"width": 64, "height": 36, "fps": 24})).unwrap();
        s.execute(
            "export.queue.add",
            serde_json::json!({"format": "wav", "path": "never-written.wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25}),
        )
        .unwrap();
        let job = Job::new(7, "Queue: a".into(), JobKind::Queue);
        s.export_queue.items[0].status = QueueStatus::Encoding;
        s.export_queue.items[0].job = Some(7);
        s.jobs.push(job.clone());
        assert!(!export_settling(&s), "it still encodes");
        job.progress.finished.store(true, Relaxed);
        assert!(export_settling(&s));
        // the result comes after the queue looked for it
        *job.result.lock().unwrap() = Some(Ok(Default::default()));
        assert!(export_settling(&s));
        s.export_queue.items[0].status = QueueStatus::Done;
        assert!(!export_settling(&s));
    }

    /// The result can come while the window looks: until the queue has taken it, there is always something to settle.
    #[test]
    fn an_export_settles_while_its_result_comes() {
        use filmcraft_engine::export_tools::QueueStatus;
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.newBarsAndTone", serde_json::json!({"name": "Bars", "width": 64, "height": 36, "seconds": 0.25})).unwrap();
        s.execute("file.newSequence", serde_json::json!({"width": 64, "height": 36, "fps": 24})).unwrap();
        s.execute(
            "export.queue.add",
            serde_json::json!({"format": "wav", "path": "never-written.wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25}),
        )
        .unwrap();
        s.export_queue.items[0].status = QueueStatus::Encoding;
        // one job a round; the worker reports them one after the other
        let jobs: Vec<Job> = (0..20_000).map(|id| Job::new(id, "Queue: a".into(), JobKind::Queue)).collect();
        let round = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                for job in &jobs {
                    round.wait();
                    *job.result.lock().unwrap() = Some(Ok(Default::default()));
                    round.wait();
                }
            });
            let mut settling = true;
            for job in &jobs {
                job.progress.finished.store(true, Relaxed);
                s.export_queue.items[0].job = Some(job.id);
                s.jobs = vec![job.clone()];
                round.wait();
                settling &= (0..8).all(|_| export_settling(&s));
                round.wait();
                settling &= export_settling(&s);
            }
            assert!(settling);
        });
    }

    /// The running text's share and counts are one reading: a worker that moves on in between does not pair one
    /// reading's share with another's counts.
    #[test]
    fn the_running_text_reads_its_share_from_its_counts() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let job = Job::new(0, "Job".into(), JobKind::Other);
        job.progress.total.store(100, Relaxed);
        job.progress.done.store(10, Relaxed);
        app.session.jobs.push(job);
        let views = job_views(&mut app);
        assert!(views[0].detail.starts_with("10 %"), "{}", views[0].detail);
        assert!(views[0].detail.contains("(10 / 100)"), "{}", views[0].detail);
    }
}
