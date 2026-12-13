//! Headless UI tests of transcribing in the background from the Text panel: the progress shows,
//! the editor stays responsive, Cancel stops it without a change, and a finished run stores the
//! transcript.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::support::{Drive, Launch, builder, demo_session, driver};
use craft_asr::transcribe::{Options, ProgressFn, SpeechError, Transcriber, Transcript};
use filmcraft_engine::project::Transcript as Saved;
use serde_json::json;

driver!(Driver);

/// A recogniser that works until `release` is set (or it is cancelled), then returns one word.
struct Slow {
    release: Arc<AtomicBool>,
}

impl Transcriber for Slow {
    fn id(&self) -> String {
        "slow".into()
    }
    fn transcribe(&self, _: &[f32], _: &Options, progress: ProgressFn) -> Result<Transcript, SpeechError> {
        for _ in 0..2000 {
            if !progress(0.5, "Transcribing") {
                return Err(SpeechError::Cancelled);
            }
            if self.release.load(Ordering::Relaxed) {
                let mut t = Saved { language: "en".into(), ..Default::default() };
                t.words.push(filmcraft_engine::project::Word::new(
                    "Hello",
                    filmcraft_engine::time::Tick::ZERO,
                    filmcraft_engine::time::Tick::from_seconds_f64(0.5),
                ));
                return Ok(filmcraft_engine::transcript::to_asr(t));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err(SpeechError::Cancelled)
    }
}

#[test]
fn transcribing_runs_in_the_background_with_progress_and_cancel() {
    let mut d = Driver::open(demo_session(), builder().with_step_dt(1.0 / 60.0));
    let release = Arc::new(AtomicBool::new(false));
    d.app().session.transcriber = Some(Arc::new(Slow { release: release.clone() }));
    d.ok("ui.panel.show", json!({"panel": "Text"}));
    d.frames(3);
    d.click("text.tab.Transcript");
    d.click("text.transcript.generate");
    // the click returns at once: the panel shows the progress while it runs
    assert!(d.has("text.transcribing.progress"), "the progress shows");
    assert!(d.app().session.project.transcripts.is_empty());
    // The panel receives the source separately from the step it translates.
    let mut stage = None;
    for _ in 0..200 {
        stage = d.app().session.transcribe_jobs.first().and_then(|job| job.stage());
        if stage.as_ref().is_some_and(|(_, step)| step == "Transcribing") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(matches!(stage, Some((name, step)) if !name.is_empty() && step == "Transcribing"));
    d.frames(1);
    // Cancel stops it, and nothing is stored
    d.click("text.transcribing.cancel");
    for _ in 0..200 {
        d.frames(1);
        if filmcraft_engine::transcript::running_job(&d.app().session).is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(filmcraft_engine::transcript::running_job(&d.app().session).is_none(), "stopped");
    assert!(d.app().session.project.transcripts.is_empty(), "a cancelled run changes nothing");

    // again, and let it finish: the transcript is stored
    d.frames(3);
    d.click("text.transcript.generate");
    assert!(d.has("text.transcribing.progress"));
    release.store(true, Ordering::Relaxed);
    for _ in 0..400 {
        d.frames(1);
        if !d.app().session.project.transcripts.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!d.app().session.project.transcripts.is_empty(), "the finished run stores its transcript");
}
