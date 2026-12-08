//! Reading the system clipboard's text, the one way every view does it: off the frame. On X11
//! the read waits for the selection's owner, which can be slow or hung, so it never runs on the
//! interface thread.

use std::sync::mpsc::{Receiver, channel};

/// The clipboard's text, read where the caller is (a background task or thread): `None` when
/// there is no text or the clipboard cannot be opened.
pub fn read_text_blocking() -> Option<String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.get_text())
        .ok()
}

/// Starts a read on its own thread and returns where the text lands; `ctx` is asked to repaint
/// then, so the frame that polls the receiver comes at once.
pub fn read_text(ctx: &egui::Context) -> Receiver<Option<String>> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(read_text_blocking());
        ctx.request_repaint();
    });
    rx
}
