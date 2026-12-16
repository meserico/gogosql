//! LISTEN / NOTIFY: a PostgreSQL connection is chosen, channels are listened
//! to on a dedicated connection of its own (the session's stays free for queries), and every
//! notification shows as it arrives: time, channel, sending backend's pid, payload.

use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as ph;
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor};
use gogosql_data::Session;
use gogosql_provider_postgresql::listener::{PgListener, PgNotification};
use std::sync::Arc;

#[derive(Default)]
pub struct PgListenTool {
    session: Option<uuid::Uuid>,
    listener: Option<PgListener>,
    /// The listening connection being opened on the task service, for the session it serves.
    connecting: Option<(uuid::Uuid, crate::tasks::Pending<PgListener>)>,
    channel: String,
    payload: String,
    filter: String,
    error: Option<String>,
    /// The listener's notifications, newest first, copied only when its version moves.
    notes: Vec<PgNotification>,
    notes_version: Option<u64>,
    dropped: u64,
    /// Indices into `notes` that pass `shown_filter`, recomputed when either changes.
    shown: Vec<usize>,
    shown_filter: Option<String>,
    /// The open PostgreSQL sessions, listed again only when the sessions change.
    /// Shared, so a frame takes it by a reference count.
    pg_sessions: Arc<[Arc<Session>]>,
    pg_sessions_key: Option<crate::state::SessionsKey>,
}

impl PgListenTool {
    /// Copies the shared notifications when they changed since the last frame, and refilters
    /// when they or the filter changed: nothing is cloned or lowered on an idle repaint.
    fn refresh_notes(&mut self, listener: &PgListener) {
        {
            let s = listener.shared.lock();
            if self.notes_version != Some(s.version()) {
                self.notes_version = Some(s.version());
                self.dropped = s.dropped();
                self.notes.clear();
                self.notes.extend(s.notifications().iter().rev().cloned());
                self.shown_filter = None;
            }
        }
        if self.shown_filter.as_deref() != Some(self.filter.as_str()) {
            let needle = self.filter.to_lowercase();
            self.shown.clear();
            self.shown.extend(
                self.notes
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| {
                        needle.is_empty()
                            || n.channel.to_lowercase().contains(&needle)
                            || n.payload.to_lowercase().contains(&needle)
                    })
                    .map(|(i, _)| i),
            );
            self.shown_filter = Some(self.filter.clone());
        }
    }
}

fn row_text(n: &PgNotification) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        n.received.format("%H:%M:%S%.3f"),
        n.channel,
        n.pid,
        n.payload
    )
}

impl PgListenTool {
    /// Opens the listening connection for `s`, closing the one of any other session; the
    /// explorer's connection menu comes here too.
    pub fn listen_on(&mut self, s: &Arc<Session>, ctx: &egui::Context, state: &AppState) {
        if self.session == Some(s.id()) {
            return;
        }
        self.session = Some(s.id());
        self.listener = None;
        self.error = None;
        if let Some((_, old)) = self.connecting.take() {
            old.cancel();
        }
        // On the task service: shown in the Task center, cancellable there.
        let session = s.clone();
        let ctx = ctx.clone();
        let task = BackgroundTaskDescriptor::new("PgListen_Opening")
            .category(BackgroundTaskCategory::Connection)
            .owner(s.id().to_string())
            .args(&[&crate::workspace::connection_name(s.descriptor())]);
        let pending = state.spawn(task, move |_, _| {
            let wake = ctx.clone();
            let listener = session
                .effective_descriptor()
                .and_then(|d| PgListener::start(&d, move || wake.request_repaint()));
            ctx.request_repaint();
            listener
        });
        self.connecting = Some((s.id(), pending));
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if self.pg_sessions_key != Some(state.sessions_key()) {
            self.pg_sessions_key = Some(state.sessions_key());
            self.pg_sessions = state
                .sessions()
                .iter()
                .filter(|&s| {
                    s.provider()
                        .id()
                        .as_str()
                        .eq_ignore_ascii_case(gogosql_provider_postgresql::PROVIDER_KEY)
                })
                .cloned()
                .collect();
        }
        let sessions = Arc::clone(&self.pg_sessions);
        let current = self
            .session
            .and_then(|id| sessions.iter().find(|s| s.id() == id).cloned());
        if self.session.is_some() && current.is_none() {
            // The session closed: so does the listening connection, and one still opening is
            // dropped as soon as it is open (its handle goes with it).
            self.session = None;
            self.listener = None;
            if let Some((_, pending)) = self.connecting.take() {
                pending.cancel();
            }
        }
        if let Some((for_session, pending)) = &self.connecting
            && let Some(result) = pending.poll()
        {
            // A listener opened for a session no longer chosen is dropped (and disconnects).
            if self.session == Some(*for_session) {
                match result {
                    Ok(listener) => self.listener = Some(listener),
                    Err(e) => self.error = Some(crate::results::file_io::error_text(&e)),
                }
            }
            self.connecting = None;
        }
        ui.horizontal(|ui| {
            ui.label(t("PgListen_Connection"));
            let name = current
                .as_ref()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| t("PgListen_Choose").to_string());
            let named = egui::ComboBox::from_id_salt("pg_listen_session")
                .selected_text(name)
                .show_ui(ui, |ui| {
                    for s in sessions.iter() {
                        if ui
                            .selectable_label(
                                self.session == Some(s.id()),
                                // Masked in privacy mode, as the selected text is.
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                            && self.session != Some(s.id())
                        {
                            self.listen_on(s, ui.ctx(), state);
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("PgListen_Connection"));
            if self.connecting.is_some() {
                ui.spinner();
            }
        });
        if sessions.is_empty() {
            ui.label(RichText::new(t("PgListen_NoSessions")).color(p.ink_muted));
        }
        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(p.danger));
        }
        let Some(listener) = self.listener.take() else {
            return;
        };
        // Taken for the frame so the panel's own caches can be refreshed beside it.
        self.listener_ui(ui, p, &listener);
        self.listener = Some(listener);
    }

    fn listener_ui(&mut self, ui: &mut Ui, p: &Palette, listener: &PgListener) {
        let (channels, error, closed) = {
            let s = listener.shared.lock();
            (s.channels.clone(), s.error.clone(), s.closed)
        };
        if let Some(error) = &error {
            ui.label(RichText::new(error).color(p.danger));
        }
        if closed {
            ui.label(RichText::new(t("PgListen_Closed")).color(p.danger));
        }
        ui.horizontal(|ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.channel)
                        .hint_text(t("PgListen_Channel"))
                        .desired_width(160.0),
                ),
                t("PgListen_Channel"),
            );
            let name = self.channel.trim().to_string();
            if widgets::button_enabled(
                ui,
                !name.is_empty() && !closed,
                Some(ph::EAR),
                t("PgListen_Listen"),
            )
            .clicked()
            {
                listener.listen(&name);
            }
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.payload)
                        .hint_text(t("PgListen_Payload"))
                        .desired_width(160.0),
                ),
                t("PgListen_Payload"),
            );
            if widgets::button_enabled(
                ui,
                !name.is_empty() && !closed,
                Some(ph::PAPER_PLANE_TILT),
                t("PgListen_Notify"),
            )
            .clicked()
            {
                listener.notify(&name, &self.payload);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("PgListen_Listening")).color(p.ink_muted));
            if channels.is_empty() {
                ui.label(RichText::new("—").color(p.ink_muted));
            }
            for c in &channels {
                if ui
                    .button(format!("{c}  {}", ph::X))
                    .on_hover_text(t("PgListen_Unlisten"))
                    .clicked()
                {
                    listener.unlisten(c);
                }
            }
        });
        ui.horizontal(|ui| {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .hint_text(t("PgListen_Filter"))
                        .desired_width(200.0),
                ),
                t("PgListen_Filter"),
            );
            // After the filter field, so a key typed this frame is already applied.
            self.refresh_notes(listener);
            let shown = &self.shown;
            ui.label(
                RichText::new(tf("PgListen_Count", &[&shown.len().to_string()])).color(p.ink_muted),
            );
            if widgets::button(ui, Some(ph::COPY), t("Menu_Edit_Copy")).clicked() {
                let text: Vec<String> = shown.iter().map(|&i| row_text(&self.notes[i])).collect();
                ui.ctx().copy_text(text.join("\n"));
            }
            if widgets::button(ui, Some(ph::TRASH), t("PgListen_Clear")).clicked() {
                listener.shared.lock().clear_notifications();
                ui.ctx().request_repaint();
            }
            if self.dropped > 0 {
                ui.label(
                    RichText::new(tf("PgListen_Dropped", &[&self.dropped.to_string()]))
                        .color(p.ink_muted),
                );
            }
        });
        let (notes, shown) = (&self.notes, &self.shown);
        TableBuilder::new(ui)
            .striped(true)
            .column(Column::auto().at_least(90.0))
            .column(Column::auto().at_least(100.0))
            .column(Column::auto().at_least(60.0))
            .column(Column::remainder())
            .header(20.0, |mut h| {
                for key in [
                    "PgListen_Time",
                    "PgListen_Channel",
                    "PgListen_Pid",
                    "PgListen_Payload",
                ] {
                    h.col(|ui| {
                        crate::widgets::header_band(ui);
                        ui.strong(t(key));
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, shown.len(), |mut row| {
                    let n = &notes[shown[row.index()]];
                    row.col(|ui| {
                        ui.label(n.received.format("%H:%M:%S%.3f").to_string());
                    });
                    row.col(|ui| {
                        ui.label(&n.channel);
                    });
                    row.col(|ui| {
                        ui.label(n.pid.to_string());
                    });
                    row.col(|ui| {
                        let r = ui.add(
                            egui::Label::new(&n.payload)
                                .truncate()
                                .sense(egui::Sense::click()),
                        );
                        if r.double_clicked() {
                            ui.ctx().copy_text(n.payload.clone());
                        }
                        r.on_hover_text(&n.payload);
                    });
                });
            });
    }
}
