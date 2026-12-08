//! A small "working…" dialog: reads something in the background (a table definition, several
//! scripts) and hands the answer to a continuation that sends the commands it calls for. Lets
//! menu entries that need catalogue data stay one click without blocking the frame.

use crate::i18n::t;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, GgsResult,
};
use gogosql_data::Session;
use std::sync::Arc;

type Continuation<T> = Box<dyn FnOnce(T, &mut AppState)>;
type Work<T> = Box<dyn FnOnce(&CancellationToken) -> GgsResult<T> + Send>;

pub struct LoadThen<T: Send + 'static> {
    title: String,
    pending: Option<Pending<T>>,
    then: Option<Continuation<T>>,
    /// The read, given the task's token: Cancel, Escape or the dialog closing stop it between
    /// items and interrupt the query running.
    work: Option<Work<T>>,
    error: Option<String>,
    session_id: uuid::Uuid,
}

impl<T: Send + 'static> LoadThen<T> {
    pub fn new(
        session: &Arc<Session>,
        title: impl Into<String>,
        work: impl FnOnce(&CancellationToken) -> GgsResult<T> + Send + 'static,
        then: impl FnOnce(T, &mut AppState) + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            pending: None,
            then: Some(Box::new(then)),
            work: Some(Box::new(work)),
            error: None,
            session_id: session.id(),
        }
    }

    pub fn boxed(self) -> crate::commands::AppCommand {
        crate::commands::AppCommand::ShowOverlay(Box::new(self))
    }
}

impl<T: Send + 'static> Overlay for LoadThen<T> {
    fn width(&self) -> f32 {
        420.0
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(p) = &self.pending {
            p.cancel();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if let Some(work) = self.work.take() {
            let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                .category(BackgroundTaskCategory::Metadata)
                .owner(self.session_id.to_string());
            self.pending = Some(state.spawn(descriptor, move |_, cancel| work(cancel)));
        }
        ui.label(
            RichText::new(&self.title)
                .size(16.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        match take_finished(&mut self.pending) {
            Some(Ok(value)) => {
                if let Some(then) = self.then.take() {
                    then(value, state);
                }
                return OverlayResult::Close;
            }
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
        if let Some(e) = &self.error {
            ui.add(
                egui::Label::new(
                    RichText::new(e).color(crate::theme::Palette::of(ui.ctx()).danger),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            if ui.button(t("Common_Close")).clicked() {
                return OverlayResult::Close;
            }
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Metadata_Loading"));
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        OverlayResult::Keep
    }
}
