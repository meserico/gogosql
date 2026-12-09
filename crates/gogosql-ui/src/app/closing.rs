//! The one close path for documents: the tab's X, middle-click, the tab menu's Close, Close
//! others and Close all, and quitting all come here. A document with unsaved work
//! ([`Document::has_unsaved_work`]) is asked about first — "Save", "Don't save" or Cancel for
//! one, "Save all", "Discard all" or Cancel for several — and a saved document closes only once
//! its save succeeded: a failed or abandoned save leaves the tab open, the document showing why.
//!
//! **State** (GoF): each document waiting on its save is polled once per frame and moves from
//! saving to closed, or back to open.

use super::{GoGoSqlApp, docking};
use crate::commands::AppCommand;
use crate::documents::{Document, DocumentId};
use crate::i18n::{t, tf};
use crate::overlays::confirmation::Confirmation;

/// The documents waiting for their save to land before they close.
#[derive(Default)]
pub struct Closing {
    waiting: Vec<Waiting>,
    /// Quit once every document waiting here has closed.
    quit_after: bool,
}

struct Waiting {
    id: DocumentId,
    /// The save was seen running (or waiting for its confirmation) at least once.
    seen_saving: bool,
}

/// Closes `ids`; unless `force`, the dirty ones are asked about first and the clean ones close
/// at once.
pub fn request(app: &mut GoGoSqlApp, ids: Vec<DocumentId>, force: bool) {
    let mut dirty = Vec::new();
    for id in ids {
        match docking::document_mut(&mut app.dock, id) {
            Some(doc) if !force && doc.has_unsaved_work() => dirty.push(id),
            Some(_) => app.remove_document(id),
            None => {}
        }
    }
    if !dirty.is_empty() {
        ask(app, dirty, false);
    }
}

/// Shows the close question for `dirty` (all in the front work session); `quit` makes the
/// answers go on quitting.
pub fn ask(app: &mut GoGoSqlApp, dirty: Vec<DocumentId>, quit: bool) {
    let names: Vec<(String, &'static str)> = docking::documents(&app.dock)
        .filter(|d| dirty.contains(&d.id()))
        .map(|d| (d.title(), d.save_label()))
        .collect();
    let dialog = question(&names, &dirty, quit);
    let now = app.now();
    let overlay = app.overlays.push(Box::new(dialog), now);
    if quit {
        app.work.quit_dialog = Some(overlay);
    }
}

/// The question itself: one document is named in the title, several are listed.
fn question(names: &[(String, &'static str)], ids: &[DocumentId], quit: bool) -> Confirmation {
    let save = vec![AppCommand::SaveAndClose {
        ids: ids.to_vec(),
        quit,
    }];
    let discard = if quit {
        vec![AppCommand::ForceQuit]
    } else {
        vec![AppCommand::CloseDocuments {
            ids: ids.to_vec(),
            force: true,
        }]
    };
    match names {
        [(name, label)] => Confirmation::new(
            tf("Shell_SaveChangesTitle", &[name]),
            tf("Shell_CloseUnsavedMessage", &[name]),
            t(label),
            save,
        )
        .alternative(t("Shell_DontSave"), discard),
        _ => {
            let list: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
            Confirmation::new(
                tf("Shell_SaveChangesManyTitle", &[&names.len().to_string()]),
                format!(
                    "{}\n\n• {}",
                    t("Shell_SaveChangesManyMessage"),
                    list.join("\n• ")
                ),
                t("Shell_SaveAll"),
                save,
            )
            .alternative(t("Shell_DiscardAll"), discard)
        }
    }
}

/// "Save" / "Save all": every document starts saving and waits here to close.
pub fn save_and_close(app: &mut GoGoSqlApp, ids: Vec<DocumentId>, quit: bool) {
    app.closing.quit_after |= quit;
    for id in ids {
        let Some(doc) = docking::document_mut(&mut app.dock, id) else {
            continue;
        };
        let started = if doc.as_sql_editor().is_some() {
            app.save_editor(id, false);
            true
        } else {
            doc.save_work(&mut app.state)
        };
        if started {
            app.closing.waiting.push(Waiting {
                id,
                seen_saving: false,
            });
        } else {
            // Nothing could start: the document stays open, and so does the app.
            app.closing.quit_after = false;
        }
    }
    poll(app);
}

/// Once per frame: closes the documents whose save landed, and lets go of those whose save
/// failed or was abandoned (they stay open).
pub fn poll(app: &mut GoGoSqlApp) {
    if app.closing.waiting.is_empty() {
        return;
    }
    let mut waiting = std::mem::take(&mut app.closing.waiting);
    waiting.retain_mut(|w| {
        let saving_file = app.saving_file(w.id);
        let Some(doc) = docking::document_mut(&mut app.dock, w.id) else {
            return false;
        };
        doc.poll_save(&mut app.state);
        let saving = saving_file || doc.is_saving();
        if !saving && !doc.has_unsaved_work() {
            app.remove_document(w.id);
            return false;
        }
        if saving {
            w.seen_saving = true;
            return true;
        }
        // Not saving and still dirty: the save failed or was cancelled, unless it has not
        // started yet (a command it queued runs next frame).
        if w.seen_saving {
            app.closing.quit_after = false;
            return false;
        }
        w.seen_saving = true;
        true
    });
    app.closing.waiting = waiting;
    sync_tabs(app);
    if app.closing.waiting.is_empty() && std::mem::take(&mut app.closing.quit_after) {
        app.state.send(AppCommand::Quit);
    }
}

/// "Cancel close" on a saving tab: the tab stays open (its save goes on) and a quit waiting on
/// it is called off.
pub fn cancel(app: &mut GoGoSqlApp, id: DocumentId) {
    app.closing.waiting.retain(|w| w.id != id);
    app.closing.quit_after = false;
    sync_tabs(app);
}

/// Publishes which tabs wait for their save, for the tab strip.
fn sync_tabs(app: &mut GoGoSqlApp) {
    let closing = &mut app.state.closing_documents;
    closing.clear();
    closing.extend(app.closing.waiting.iter().map(|w| w.id));
}

/// Whether `doc`'s unsaved work would be lost by quitting (a script's text comes back with the
/// work session, so it is not).
pub fn loses_work(doc: &dyn Document) -> bool {
    doc.has_unsaved_work() && !doc.restores_unsaved_work()
}
