//! The 28 px status bar, extended with: the
//! connection, server version, read-only and environment badges, caret position, rows and time
//! of the last run, the pending-transaction indicator, running tasks and unread notifications.

use crate::commands::AppCommand;
use crate::docking::ToolKind;
use crate::documents::DocumentStatus;
use crate::i18n::{format_elapsed, t, tf};
use crate::icons;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets;
use egui::{
    Align, Color32, CornerRadius, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2,
};

/// Draws the status bar across `rect`.
pub fn show(ui: &mut Ui, rect: Rect, state: &mut AppState, status: &DocumentStatus) {
    let p = Palette::of(ui.ctx());
    let corner = crate::shell::window_frame::radius(ui);
    let bottom = CornerRadius {
        sw: corner,
        se: corner,
        ..CornerRadius::ZERO
    };
    ui.painter().rect_filled(rect, bottom, p.chrome);
    ui.painter().line_segment(
        [rect.left_top(), rect.right_top()],
        Stroke::new(1.0, p.border),
    );

    let inner = rect.shrink2(Vec2::new(10.0, 0.0));
    let mut bar = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    bar.spacing_mut().item_spacing.x = 8.0;
    let small = |text: String| RichText::new(text).size(12.0);
    crate::workspace::menus::status_session(&mut bar, state);

    // The connection the user is working against: the document's only. A document without one
    // says so, rather than showing an unrelated session it would not run against.
    let session = state.active_session.and_then(|id| state.find_session(id));
    match &session {
        None => {
            bar.label(RichText::new(icons::DISCONNECT).size(13.0).color(p.muted));
            bar.label(small(t("StatusBar_NoConnection")).color(p.muted));
        }
        Some(session) => {
            let descriptor = session.descriptor();
            let tint = gogosql_abstractions::connection_options::connection_color(descriptor)
                .map(crate::theme::rgb);
            if let Some(color) = tint {
                // The connection's own colour paints a band along the status bar.
                ui.painter().rect_filled(
                    Rect::from_min_max(rect.left_top(), egui::pos2(rect.right(), rect.top() + 3.0)),
                    CornerRadius::ZERO,
                    color,
                );
            }
            bar.label(
                RichText::new(icons::DATABASE)
                    .size(13.0)
                    .color(tint.unwrap_or(p.success)),
            );
            let product = session
                .server_info()
                .map(|s| s.product_name)
                .unwrap_or_else(|| descriptor.provider_id.to_string());
            bar.label(small(format!(
                "{} · {product}",
                crate::workspace::connection_name(descriptor)
            )));
            if let Some(info) = session.server_info()
                && !info.server_version.is_empty()
            {
                bar.label(small(info.server_version).color(p.muted));
            }
            let env = descriptor.environment;
            widgets::soft_badge(&mut bar, &t(env.key()), p.environment(env));
            if descriptor.is_read_only {
                widgets::soft_badge(
                    &mut bar,
                    &format!("{} {}", icons::LOCK, t("Connection_ReadOnlyBadge")),
                    p.warning,
                );
            }
        }
    }
    if status.pending_transaction {
        widgets::soft_badge(
            &mut bar,
            &format!("{} {}", icons::COMMIT, t("StatusBar_PendingTransaction")),
            p.warning,
        )
        .on_hover_text(t("StatusBar_PendingTransactionTip"));
    }
    crate::workspace::menus::status_badges(&mut bar, state);

    // Right side, laid out from the right edge.
    bar.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let unread = state.notifications.unread_count();
        if unread > 0 {
            let r = indicator(ui, |ui| {
                widgets::badge(ui, &unread.to_string(), p.danger, Color32::WHITE);
            })
            .on_hover_text(t("Menu_View_Notifications"));
            if r.clicked() {
                state.send(AppCommand::ShowTool(ToolKind::Notifications));
            }
        }
        let active = state.tasks.active().len();
        if active > 0 {
            let r = indicator(ui, |ui| {
                ui.label(small(active.to_string()));
                ui.label(RichText::new(icons::TASKS).size(13.0).color(p.muted));
                widgets::indeterminate_bar(ui, 70.0, 4.0);
            })
            .on_hover_text(tf("StatusBar_TasksRunning", &[&active]));
            if r.clicked() {
                state.send(AppCommand::ShowTool(ToolKind::TaskCenter));
            }
        }
        if let Some((rows, elapsed)) = status.last_run {
            ui.label(
                small(format!(
                    "{} · {}",
                    tf("Results_RowCount", &[&rows]),
                    format_elapsed(elapsed)
                ))
                .color(p.muted),
            );
        }
        if let Some((line, col)) = status.caret {
            ui.label(small(tf("StatusBar_Caret", &[&line, &col])).color(p.muted));
        }
    });
}

/// An indicator is a button without a button's chrome: it reads as part of the status bar.
fn indicator(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let p = Palette::of(ui.ctx());
    // The hover fill goes under the content, so its slot is reserved before the content is drawn.
    let background = ui.painter().add(egui::Shape::Noop);
    let response = ui
        .scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                add(ui);
                ui.add_space(4.0);
            });
        })
        .response;
    if response.hovered() {
        ui.painter().set(
            background,
            egui::epaint::RectShape::filled(
                response.rect.expand2(Vec2::new(0.0, 2.0)),
                CornerRadius::same(4),
                p.hover,
            ),
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
