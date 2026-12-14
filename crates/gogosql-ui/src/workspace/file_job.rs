//! A file read or write of the preferences (settings and pack files, the editor font, plugin
//! modules) run on its own thread, so the frame never waits on the disk. The view keeps the
//! job and polls it once per frame; a repaint is requested when it finishes.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// One background file job and its answer.
pub struct FileJob<T> {
    receiver: Receiver<T>,
}

/// Where a job is.
#[derive(Debug, PartialEq, Eq)]
pub enum JobPoll<T> {
    Running,
    Done(T),
    /// The work ended without an answer (it panicked, or its thread never started).
    Lost,
}

impl<T: Send + 'static> FileJob<T> {
    /// Runs `work` on a new thread; the answer wakes the interface.
    pub fn spawn(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Self {
        let (tx, receiver) = channel();
        let ctx = ctx.clone();
        let run = move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        };
        if let Err(e) = std::thread::Builder::new()
            .name("gogosql-file-job".into())
            .spawn(run)
        {
            // No thread: the sender is gone with the closure, so the job polls as `Lost`.
            tracing::warn!(target: "gogosql_ui", "A file job could not start: {e}");
        }
        Self { receiver }
    }

    pub fn poll(&self) -> JobPoll<T> {
        match self.receiver.try_recv() {
            Ok(answer) => JobPoll::Done(answer),
            Err(TryRecvError::Empty) => JobPoll::Running,
            Err(TryRecvError::Disconnected) => JobPoll::Lost,
        }
    }
}

/// The one way a view picks up its job: `None` while it runs (or when there is none);
/// otherwise the job is cleared and its answer returned, or the localized "lost" error, so a
/// lost job never leaves the view busy.
pub fn take_finished<T: Send + 'static>(job: &mut Option<FileJob<T>>) -> Option<Result<T, String>> {
    let outcome = match job.as_ref()?.poll() {
        JobPoll::Running => return None,
        JobPoll::Done(answer) => Ok(answer),
        JobPoll::Lost => Err(crate::i18n::t("Prefs_FileJobLost").to_string()),
    };
    *job = None;
    Some(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_panics_is_reported_lost_and_cleared() {
        let ctx = egui::Context::default();
        let mut job = Some(FileJob::<u8>::spawn(&ctx, || panic!("boom")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let outcome = loop {
            if let Some(o) = take_finished(&mut job) {
                break o;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(outcome.is_err());
        assert!(job.is_none());
        let mut ok = Some(FileJob::spawn(&ctx, || 7u8));
        let outcome = loop {
            if let Some(o) = take_finished(&mut ok) {
                break o;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(outcome, Ok(7));
    }
}
