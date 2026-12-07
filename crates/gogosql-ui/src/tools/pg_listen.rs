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
use gogosql_provider_postgresql::listener::{PgListener, PgNotification};
use parking_lot::Mutex;
use std::sync::Arc;

type Connecting = Arc<Mutex<Option<Result<PgListener, String>>>>;

#[derive(Default)]
pub struct PgListenTool {
    session: Option<uuid::Uuid>,
    listener: Option<PgListener>,
    connecting: Option<Connecting>,
    channel: String,
    payload: String,
    filter: String,
    error: Option<String>,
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
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let sessions: Vec<_> = state
            .sessions()
            .into_iter()
            .filter(|s| {
                s.provider()
                    .id()
                    .as_str()
                    .eq_ignore_ascii_case(gogosql_provider_postgresql::PROVIDER_KEY)
            })
            .collect();
        if let Some(slot) = &self.connecting
            && let Some(result) = slot.lock().take()
        {
            match result {
                Ok(listener) => self.listener = Some(listener),
                Err(e) => self.error = Some(e),
            }
        }
        if self
            .connecting
            .as_ref()
            .is_some_and(|_| self.listener.is_some() || self.error.is_some())
        {
            self.connecting = None;
        }
        let current = self
            .session
            .and_then(|id| sessions.iter().find(|s| s.id() == id).cloned());
        if self.session.is_some() && current.is_none() {
            // The session closed: so does the listening connection.
            self.session = None;
            self.listener = None;
        }
        ui.horizontal(|ui| {
            ui.label(t("PgListen_Connection"));
            let name = current
                .as_ref()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| t("PgListen_Choose"));
            let named = egui::ComboBox::from_id_salt("pg_listen_session")
                .selected_text(name)
                .show_ui(ui, |ui| {
                    for s in &sessions {
                        if ui
                            .selectable_label(
                                self.session == Some(s.id()),
                                &s.descriptor().display_name,
                            )
                            .clicked()
                            && self.session != Some(s.id())
                        {
                            self.session = Some(s.id());
                            self.listener = None;
                            self.error = None;
                            let slot: Connecting = Arc::new(Mutex::new(None));
                            self.connecting = Some(slot.clone());
                            let session = s.clone();
                            let ctx = ui.ctx().clone();
                            std::thread::spawn(move || {
                                let wake_ctx = ctx.clone();
                                let result = session
                                    .effective_descriptor()
                                    .and_then(|d| {
                                        PgListener::start(&d, move || wake_ctx.request_repaint())
                                    })
                                    .map_err(|e| e.to_string());
                                *slot.lock() = Some(result);
                                ctx.request_repaint();
                            });
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, &t("PgListen_Connection"));
            if self.connecting.is_some() {
                ui.spinner();
            }
        });
        if sessions.is_empty() {
            ui.label(RichText::new(t("PgListen_NoSessions")).color(p.muted));
        }
        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(p.danger));
        }
        let Some(listener) = &self.listener else {
            return;
        };
        let (channels, notifications, error, closed) = {
            let s = listener.shared.lock();
            (
                s.channels.clone(),
                s.notifications.clone(),
                s.error.clone(),
                s.closed,
            )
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
                &t("PgListen_Channel"),
            );
            let name = self.channel.trim().to_string();
            if widgets::button_enabled(
                ui,
                !name.is_empty() && !closed,
                Some(ph::EAR),
                &t("PgListen_Listen"),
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
                &t("PgListen_Payload"),
            );
            if widgets::button_enabled(
                ui,
                !name.is_empty() && !closed,
                Some(ph::PAPER_PLANE_TILT),
                &t("PgListen_Notify"),
            )
            .clicked()
            {
                listener.notify(&name, &self.payload);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("PgListen_Listening")).color(p.muted));
            if channels.is_empty() {
                ui.label(RichText::new("—").color(p.muted));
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
                &t("PgListen_Filter"),
            );
            let needle = self.filter.to_lowercase();
            let shown: Vec<&PgNotification> = notifications
                .iter()
                .filter(|n| {
                    needle.is_empty()
                        || n.channel.to_lowercase().contains(&needle)
                        || n.payload.to_lowercase().contains(&needle)
                })
                .collect();
            ui.label(
                RichText::new(tf("PgListen_Count", &[&shown.len().to_string()])).color(p.muted),
            );
            if widgets::button(ui, Some(ph::COPY), &t("Menu_Edit_Copy")).clicked() {
                let text: Vec<String> = shown.iter().map(|n| row_text(n)).collect();
                ui.ctx().copy_text(text.join("\n"));
            }
            if widgets::button(ui, Some(ph::TRASH), &t("PgListen_Clear")).clicked() {
                listener.shared.lock().notifications.clear();
            }
        });
        let needle = self.filter.to_lowercase();
        let shown: Vec<&PgNotification> = notifications
            .iter()
            .rev()
            .filter(|n| {
                needle.is_empty()
                    || n.channel.to_lowercase().contains(&needle)
                    || n.payload.to_lowercase().contains(&needle)
            })
            .collect();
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
                        ui.strong(t(key));
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, shown.len(), |mut row| {
                    let n = shown[row.index()];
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
