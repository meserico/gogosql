//! A file read or write of the preferences (settings and pack files, the editor font, plugin
//! modules) run on its own thread, so the frame never waits on the disk. The view keeps the
//! job and polls it once per frame; a repaint is requested when it finishes.

use std::sync::mpsc::{Receiver, channel};

/// One background file job and its answer.
pub struct FileJob<T> {
    receiver: Receiver<T>,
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
            // No thread left: the job reports nothing and the view stays usable.
            tracing::warn!(target: "gogosql_ui", "A file job could not start: {e}");
        }
        Self { receiver }
    }

    /// The answer once the work is done; `None` while it runs.
    pub fn poll(&self) -> Option<T> {
        self.receiver.try_recv().ok()
    }
}
