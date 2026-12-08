//! The workbench's entries in the title-bar menus, the work-session switcher of the title bar,
//! and its badges in the status bar.

use super::{WorkbenchCommand as W, wb};
use crate::commands::AppCommand;
use crate::docking::ToolKind;
use crate::gestures;
use crate::i18n::t;
use crate::state::AppState;
use crate::theme::Palette;
use egui::{Button, KeyboardShortcut, RichText, Ui, Vec2};
use egui_phosphor::regular as ph;

fn item(
    ui: &mut Ui,
    icon: &str,
    key: &str,
    shortcut: Option<&KeyboardShortcut>,
    enabled: bool,
) -> bool {
    let mut button = Button::new(format!("{icon}  {}", t(key))).min_size(Vec2::new(220.0, 0.0));
    if let Some(s) = shortcut {
        button =
            button.shortcut_text(RichText::new(gestures::text(&gestures::effective(s))).size(12.0));
    }
    let clicked = ui.add_enabled(enabled, button).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// File menu additions.
pub fn file_menu(ui: &mut Ui, state: &mut AppState, has_editor: bool) {
    ui.separator();
    if item(
        ui,
        ph::ARROW_COUNTER_CLOCKWISE,
        "Workbench_ReopenClosedTab",
        Some(&gestures::REOPEN_CLOSED_TAB),
        true,
    ) {
        state.send(wb(W::ReopenClosedTab));
    }
    if item(
        ui,
        ph::CLOCK_COUNTER_CLOCKWISE,
        "LocalHistory_Title",
        Some(&gestures::LOCAL_HISTORY),
        has_editor,
    ) {
        state.send(wb(W::LocalHistory));
    }
    if item(
        ui,
        ph::STACK,
        "WorkSession_Manage",
        Some(&gestures::SWITCH_WORK_SESSION),
        true,
    ) {
        state.send(wb(W::ShowWorkSessions));
    }
}

/// View menu additions.
pub fn view_menu(ui: &mut Ui, state: &mut AppState) {
    ui.separator();
    if item(
        ui,
        ph::MAGNIFYING_GLASS,
        "Workbench_OpenAnything",
        Some(&gestures::OPEN_ANYTHING),
        true,
    ) {
        state.send(wb(W::OpenAnything));
    }
    if item(ui, ph::BOOKMARK_SIMPLE, "Panel_Bookmarks", None, true) {
        state.send(AppCommand::ShowTool(ToolKind::Bookmarks));
    }
    if item(ui, ph::BROADCAST, "PgListen_Title", None, true) {
        state.send(AppCommand::ShowTool(ToolKind::PgListen));
    }
    if item(
        ui,
        ph::BOOKMARK_SIMPLE,
        "Workbench_ToggleBookmark",
        Some(&gestures::TOGGLE_BOOKMARK),
        true,
    ) {
        state.send(wb(W::ToggleBookmark));
    }
    if item(
        ui,
        ph::ARROW_SQUARE_OUT,
        "Workbench_NextPanel",
        Some(&gestures::NEXT_PANEL),
        true,
    ) {
        state.send(wb(W::NextPanel));
    }
    let privacy = state.settings.ext.privacy_mode;
    let key = if privacy { "Privacy_Off" } else { "Privacy_On" };
    if item(ui, ph::EYE_SLASH, key, None, true) {
        state.send(wb(W::TogglePrivacy));
    }
}

/// Database menu additions.
pub fn database_menu(ui: &mut Ui, state: &mut AppState, has_session: bool) {
    ui.separator();
    if item(
        ui,
        ph::MAGNIFYING_GLASS,
        "Workbench_SearchData",
        Some(&gestures::SEARCH_DATA),
        has_session,
    ) {
        state.send(wb(W::SearchData));
    }
    if item(ui, ph::CODE, "Workbench_SearchSource", None, has_session) {
        state.send(wb(W::SearchSource));
    }
    ui.separator();
    if item(ui, ph::UPLOAD_SIMPLE, "Connections_Export", None, true) {
        state.send(wb(W::ExportConnections));
    }
    if item(ui, ph::DOWNLOAD_SIMPLE, "Connections_Import", None, true) {
        state.send(wb(W::ImportConnections));
    }
}

/// Tools menu additions.
pub fn tools_menu(ui: &mut Ui, state: &mut AppState) {
    ui.separator();
    if item(
        ui,
        ph::SPARKLE,
        "Assistant_Title",
        Some(&gestures::ASSISTANT),
        true,
    ) {
        state.send(wb(W::ShowAssistant));
    }
    if item(
        ui,
        ph::LOCK_KEY,
        "Lock_Now",
        Some(&gestures::LOCK),
        !state.settings.ext.lock_pin_hash.is_empty(),
    ) {
        state.send(wb(W::Lock));
    }
    // The user's external tools (Preferences ▸ Extensions), read in place: the command is
    // queued after the list is drawn.
    ui.separator();
    let mut chosen = None;
    ui.menu_button(format!("{}  {}", ph::WRENCH, t("Tools_Title")), |ui| {
        let tools = &state.settings.ext.external_tools;
        if tools.is_empty() {
            ui.label(RichText::new(t("Tools_None")).weak());
        }
        for (i, tool) in tools.iter().enumerate() {
            if ui
                .button(format!("{}  {}", ph::TERMINAL_WINDOW, tool.name))
                .clicked()
            {
                chosen = Some(wb(W::RunExternalTool(i)));
                ui.close();
            }
        }
        ui.separator();
        if ui.button(t("Tools_Configure")).clicked() {
            chosen = Some(AppCommand::ShowPreferences);
            ui.close();
        }
    });
    if let Some(command) = chosen {
        state.send(command);
    }
    crate::workspace::plugins::menu(ui, state);
}

/// The work-session selector of the title bar: a pill with the session's colour, its name and a
/// chevron; a click lists the sessions and the session actions. Drawn over the bar's drag area,
/// it takes its own clicks and leaves the rest of the bar to move the window.
pub fn session_switcher(ui: &mut Ui, state: &mut AppState) {
    let view = crate::workspace::sessions_view::get(&state.ctx);
    let p = Palette::of(ui.ctx());
    // Before a session is chosen (the start page) the pill names the page.
    let none = if view.active().is_none() {
        t("Sessions_PageTitle").to_string()
    } else {
        String::new()
    };
    let (name, color) = match view.active() {
        Some(s) => (s.name.as_str(), p.session(s.color)),
        None => (none.as_str(), p.muted),
    };
    ui.add_space(10.0);
    let font = egui::FontId::new(12.5, crate::theme::semibold_family());
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "●",
        0.0,
        egui::TextFormat::simple(egui::FontId::proportional(13.0), color),
    );
    job.append(
        name,
        6.0,
        egui::TextFormat::simple(font.clone(), crate::theme::TITLE_BAR_TEXT),
    );
    job.append(
        ph::CARET_DOWN,
        8.0,
        egui::TextFormat::simple(
            egui::FontId::proportional(11.0),
            crate::theme::TITLE_BAR_TEXT,
        ),
    );
    let button = Button::new(job)
        .fill(crate::theme::TITLE_BAR_PILL)
        .stroke(egui::Stroke::new(1.5, color))
        .corner_radius(egui::CornerRadius::same(14))
        .min_size(Vec2::new(0.0, 26.0));
    let response = egui::containers::menu::MenuButton::from_button(button)
        .ui(ui, |ui| {
            let global = ui.ctx().global_style();
            *ui.style_mut() = (*global).clone();
            for s in &view.sessions {
                let mut job = egui::text::LayoutJob::default();
                let fg = Palette::of(ui.ctx()).foreground;
                job.append(
                    if s.active { ph::CHECK } else { " " },
                    0.0,
                    egui::TextFormat::simple(egui::FontId::proportional(13.0), fg),
                );
                job.append(
                    "●",
                    8.0,
                    egui::TextFormat::simple(egui::FontId::proportional(13.0), p.session(s.color)),
                );
                job.append(
                    &s.name,
                    8.0,
                    egui::TextFormat::simple(egui::FontId::proportional(13.0), fg),
                );
                let r = ui.add(Button::selectable(s.active, job).min_size(Vec2::new(240.0, 0.0)));
                let r = crate::workspace::keyboard::named(r, &s.name);
                if r.clicked() {
                    if !s.active {
                        state.send(wb(W::SwitchWorkSession(s.id)));
                    }
                    ui.close();
                }
            }
            ui.separator();
            if item(ui, ph::PLUS, "Sessions_NewEllipsis", None, true) {
                state.send(wb(W::StartNewWorkSession));
            }
            if item(
                ui,
                ph::SQUARES_FOUR,
                "Sessions_All",
                Some(&gestures::SWITCH_WORK_SESSION),
                true,
            ) {
                state.send(wb(W::ShowWorkSessions));
            }
            if let Some(active) = view.active()
                && item(ui, ph::PENCIL_SIMPLE, "Sessions_RenameEllipsis", None, true)
            {
                state.send(wb(W::StartRenameWorkSession(active.id)));
            }
        })
        .0;
    let response = crate::workspace::keyboard::named(response, t("WorkSession_Switch"));
    response.on_hover_text(t("WorkSession_Switch"));
}

/// The work session in the status bar: its colour and name; a click shows every session.
pub fn status_session(ui: &mut Ui, state: &mut AppState) {
    let view = crate::workspace::sessions_view::get(&state.ctx);
    let Some(active) = view.active() else {
        return;
    };
    let p = Palette::of(ui.ctx());
    let color = p.session(active.color);
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "●",
        0.0,
        egui::TextFormat::simple(egui::FontId::proportional(12.0), color),
    );
    job.append(
        &active.name,
        6.0,
        egui::TextFormat::simple(egui::FontId::proportional(12.0), p.foreground),
    );
    let r = ui.add(
        Button::new(job)
            .fill(color.gamma_multiply(0.16))
            .stroke(egui::Stroke::NONE)
            .corner_radius(egui::CornerRadius::same(6)),
    );
    let r = crate::workspace::keyboard::named(r, t("Sessions_All"));
    if r.on_hover_text(t("Sessions_All")).clicked() {
        state.send(wb(W::ShowWorkSessions));
    }
}

/// Badges of the status bar: privacy mode and the "UPDATE/DELETE without WHERE" warning of the
/// editor in front.
pub fn status_badges(ui: &mut Ui, state: &AppState) {
    let p = Palette::of(ui.ctx());
    if state.settings.ext.privacy_mode {
        crate::widgets::soft_badge(
            ui,
            &format!("{} {}", ph::EYE_SLASH, t("Privacy_Badge")),
            p.accent,
        );
    }
    let lines: Option<Vec<usize>> = state
        .ctx
        .data(|d| d.get_temp(egui::Id::unique(crate::workspace::UNBOUNDED_KEY)));
    if let Some(lines) = lines.filter(|l| !l.is_empty()) {
        // The line list is joined only while the badge is hovered, not every frame.
        crate::widgets::soft_badge(
            ui,
            &format!("{} {}", ph::WARNING, t("Safety_UnboundedBadge")),
            p.danger,
        )
        .on_hover_ui(|ui| {
            let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
            ui.label(crate::i18n::tf(
                "Safety_UnboundedMessage",
                &[&text.join(", ")],
            ));
        });
    }
}
