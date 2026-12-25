//! One pending setup at a time. The UI only polls and cancels.
use crate::link::OpenError;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

pub(super) enum Progress<T> {
    Pending,
    Superseded,
    Complete(Result<T, OpenError>),
}

pub(super) struct Opening<T> {
    reply: mpsc::Receiver<Result<T, OpenError>>,
    cancelled: Arc<AtomicBool>,
}

impl<T: Send + 'static> Opening<T> {
    pub(super) fn start(
        work: impl FnOnce(&AtomicBool) -> Result<T, OpenError> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (send, reply) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        std::thread::Builder::new().name("filmcraft-preview-resume".into()).spawn(move || {
            let result = work(&flag);
            if !flag.load(Ordering::Acquire) {
                let _ = send.send(result);
            }
            drop(send);
            wake();
        })?;
        Ok(Self { reply, cancelled })
    }

    pub(super) fn poll(&self, exporting: bool) -> Progress<T> {
        if exporting {
            self.cancelled.store(true, Ordering::Release);
        }
        let reply = match self.reply.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Disconnected) => Err(OpenError::Failed("preview setup interrupted".into())),
            Err(mpsc::TryRecvError::Empty) => return Progress::Pending,
        };
        // A restart can race the response, including after the worker sent
        // a valid session and before the next monitor paint.
        if self.cancelled.load(Ordering::Acquire) { Progress::Superseded } else { Progress::Complete(reply) }
    }
}

impl<T> Drop for Opening<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_export_rejects_both_loading_and_already_queued_preview() {
        for queued in [false, true] {
            let (release, gate) = mpsc::channel();
            let (wake, done) = mpsc::channel();
            let pending = Opening::start(
                move |_| {
                    gate.recv().unwrap();
                    Ok("old project")
                },
                move || wake.send(()).unwrap(),
            )
            .unwrap();
            assert!(matches!(pending.poll(false), Progress::Pending));
            if !queued {
                assert!(matches!(pending.poll(true), Progress::Pending));
            }
            release.send(()).unwrap();
            done.recv().unwrap();
            // The new export might even have finished by the next poll.
            assert!(matches!(pending.poll(queued), Progress::Superseded));
        }
        let (wake, done) = mpsc::channel();
        let latest = Opening::start(|_| Ok("new project"), move || wake.send(()).unwrap()).unwrap();
        done.recv().unwrap();
        assert!(matches!(latest.poll(false), Progress::Complete(Ok("new project"))));
    }
}
