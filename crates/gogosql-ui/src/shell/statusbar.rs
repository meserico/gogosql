//! The 24 px status bar (`code_small` in `ink_muted` on `surface`), extended with: the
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
use egui::{Align, CornerRadius, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder, Vec2};

/// Draws the status bar across `rect`.
pub fn show(ui: &mut Ui, rect: Rect, state: &mut AppState, status: &DocumentStatus) {
    let p = Palette::of(ui.ctx());
    let corner = crate::shell::window_frame::radius(ui);
    let bottom = CornerRadius {
        sw: corner,
        se: corner,
        ..CornerRadius::ZERO
    };
    ui.painter().rect_filled(rect, bottom, p.surface);
    ui.painter().line_segment(
        [rect.left_top(), rect.right_top()],
        Stroke::new(1.0, p.border),
    );

    // A little room inside the bar, so its chips never touch its edges.
    let inner = rect.shrink2(Vec2::new(10.0, 3.0));
    let mut bar = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    bar.spacing_mut().item_spacing.x = 8.0;
    // The bar is lower than a control (24 against 28 px): its chips and buttons are sized to
    // it, so nothing is laid out past its bottom edge and cut off by the window.
    bar.spacing_mut().interact_size.y = inner.height();
    bar.spacing_mut().button_padding.y = 1.0;
    let small = |text: String| {
        RichText::new(text)
            .font(crate::theme::font::code_small())
            .color(p.ink_muted)
    };
    crate::workspace::menus::status_session(&mut bar, state);
    parked_connections(&mut bar, state);

    // The connection the user is working against: the document's only. A document without one
    // says so, rather than showing an unrelated session it would not run against.
    let session = state.active_session.and_then(|id| state.find_session(id));
    match &session {
        None => {
            bar.label(
                RichText::new(icons::DISCONNECT)
                    .size(13.0)
                    .color(p.ink_muted),
            );
            bar.label(small(t("StatusBar_NoConnection").to_string()).color(p.ink_muted));
        }
        Some(session) => {
            let descriptor = session.descriptor();
            let tint = gogosql_abstractions::connection_options::connection_color(descriptor)
                .map(crate::theme::rgb);
            if let Some(color) = tint {
                // The connection's own colour is a band at the bar's left edge, never a fill.
                ui.painter().rect_filled(
                    Rect::from_min_size(
                        rect.left_top(),
                        egui::vec2(crate::theme::STROKE_ENV, rect.height()),
                    ),
                    CornerRadius::ZERO,
                    color,
                );
            }
            bar.label(RichText::new(icons::DATABASE).size(13.0).color(p.success));
            // Read once: the server information is behind a lock and cloned out of it.
            let info = session.server_info();
            let product = info
                .as_ref()
                .map(|s| s.product_name.as_str())
                .unwrap_or_else(|| descriptor.provider_id.as_str());
            bar.label(small(format!(
                "{} · {product}",
                crate::workspace::connection_name(descriptor)
            )));
            if let Some(info) = info
                && !info.server_version.is_empty()
            {
                bar.label(small(info.server_version).color(p.ink_muted));
            }
            let env = descriptor.environment;
            widgets::soft_badge(&mut bar, t(env.key()), p.environment(env));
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
            let name = t("Menu_View_Notifications");
            let r = indicator(ui, name, |ui| {
                widgets::badge(ui, &unread.to_string(), p.danger_soft, p.danger);
            })
            .on_hover_text(name);
            if r.clicked() {
                state.send(AppCommand::ShowTool(ToolKind::Notifications));
            }
        }
        let active = state.tasks.active_count();
        if active > 0 {
            let name = tf("StatusBar_TasksRunning", &[&active]);
            let r = indicator(ui, &name, |ui| {
                ui.label(small(active.to_string()));
                ui.label(RichText::new(icons::TASKS).size(13.0).color(p.ink_muted));
                widgets::indeterminate_bar(ui, 70.0, 4.0);
            })
            .on_hover_text(name.as_str());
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
                .color(p.ink_muted),
            );
        }
        if let Some((line, col)) = status.caret {
            ui.label(small(tf("StatusBar_Caret", &[&line, &col])).color(p.ink_muted));
        }
    });
}

/// The connections other work sessions keep open (parked while they are not in front): an
/// icon and their count, the sessions and connections in the tooltip; a click shows the work
/// sessions page, where the user switches.
fn parked_connections(ui: &mut Ui, state: &mut AppState) {
    let view = crate::workspace::sessions_view::get(&state.ctx);
    let count = view.parked_count();
    if count == 0 {
        return;
    }
    let p = Palette::of(ui.ctx());
    let name = tf("StatusBar_ParkedConnections", &[&count]);
    let r = indicator(ui, &name, |ui| {
        ui.label(RichText::new(icons::CONNECT).size(13.0).color(p.ink_muted));
        ui.label(RichText::new(count.to_string()).size(12.0));
    })
    .on_hover_ui(|ui| {
        ui.label(RichText::new(&name).strong());
        for parked in &view.parked {
            ui.label(format!(
                "{} \u{2192} {}",
                parked.session,
                parked.connections.join(", ")
            ));
        }
    });
    if r.clicked() {
        state.send(crate::workspace::wb(
            crate::workspace::WorkbenchCommand::ShowWorkSessions,
        ));
    }
}

/// An indicator is a button without a button's chrome: it reads as part of the status bar.
/// A clickable status-bar item; `name` is what a screen reader announces for it.
fn indicator(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui)) -> egui::Response {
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
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    if response.hovered() {
        ui.painter().set(
            background,
            egui::epaint::RectShape::filled(
                response.rect.expand2(Vec2::new(0.0, 2.0)),
                CornerRadius::same(4),
                p.surface_hover,
            ),
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
