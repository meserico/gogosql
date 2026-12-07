//! Native file dialogs off the UI thread: the dialog runs on its own thread and the view polls
//! for the answer, so the window keeps painting while the dialog is open.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// What the answer is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogPurpose {
    OpenScript,
    /// Save the editor; `close_after` closes it once written.
    SaveScript {
        document: crate::documents::DocumentId,
        close_after: bool,
    },
    /// Any other caller identified by a free-form tag (phase 2 wizards, exports).
    Other(String),
}

/// Answers queued by automated UI tests: while any is queued, a dialog takes the next one
/// instead of opening a native window (which a headless test cannot answer).
static SCRIPTED: parking_lot::Mutex<std::collections::VecDeque<Option<PathBuf>>> =
    parking_lot::Mutex::new(std::collections::VecDeque::new());

/// Queues the answers the next dialogs give (`None`: cancelled). For UI tests.
pub fn script_answers(answers: impl IntoIterator<Item = Option<PathBuf>>) {
    SCRIPTED.lock().extend(answers);
}

/// A scripted answer, when one is queued.
fn scripted(purpose: &DialogPurpose) -> Option<PendingDialog> {
    let answer = SCRIPTED.lock().pop_front()?;
    let (tx, rx) = channel();
    let _ = tx.send(answer);
    Some(PendingDialog {
        purpose: purpose.clone(),
        receiver: rx,
    })
}

/// A dialog that has been opened and not answered yet.
pub struct PendingDialog {
    pub purpose: DialogPurpose,
    receiver: Receiver<Option<PathBuf>>,
}

impl PendingDialog {
    /// `Some(answer)` once the user closed the dialog (`None` inside when they cancelled).
    pub fn poll(&self) -> Option<Option<PathBuf>> {
        match self.receiver.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(None),
        }
    }
}

/// Asks for a file to open.
pub fn open_file(
    ctx: &egui::Context,
    purpose: DialogPurpose,
    title: String,
    filters: Vec<(String, Vec<String>)>,
) -> PendingDialog {
    if let Some(dialog) = scripted(&purpose) {
        return dialog;
    }
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new().set_title(title);
        for (name, extensions) in &filters {
            dialog = dialog.add_filter(name.clone(), extensions);
        }
        let _ = tx.send(dialog.pick_file());
        ctx.request_repaint();
    });
    PendingDialog {
        purpose,
        receiver: rx,
    }
}

/// Asks where to save a file.
pub fn save_file(
    ctx: &egui::Context,
    purpose: DialogPurpose,
    title: String,
    suggested: String,
    filters: Vec<(String, Vec<String>)>,
) -> PendingDialog {
    if let Some(dialog) = scripted(&purpose) {
        return dialog;
    }
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new()
            .set_title(title)
            .set_file_name(suggested);
        for (name, extensions) in &filters {
            dialog = dialog.add_filter(name.clone(), extensions);
        }
        let _ = tx.send(dialog.save_file());
        ctx.request_repaint();
    });
    PendingDialog {
        purpose,
        receiver: rx,
    }
}

/// Asks for a folder.
pub fn pick_folder(ctx: &egui::Context, purpose: DialogPurpose, title: String) -> PendingDialog {
    if let Some(dialog) = scripted(&purpose) {
        return dialog;
    }
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(rfd::FileDialog::new().set_title(title).pick_folder());
        ctx.request_repaint();
    });
    PendingDialog {
        purpose,
        receiver: rx,
    }
}
