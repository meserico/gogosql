//! The 40 px title bar: the app icon, the menus, the title and
//! the caption buttons. It is the window's caption: dragging it moves the window and a double
//! click maximizes, as a system title bar does.

use crate::commands::{AppCommand, EditorAction, ExecuteScope};
use crate::docking::ToolKind;
use crate::gestures;
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{paint_gradient, title_bar_stops};
use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, KeyboardShortcut, Layout, Rect, RichText,
    Sense, Ui, UiBuilder, Vec2, ViewportCommand,
};

/// What the menus need to know to enable their entries.
pub struct MenuContext {
    pub has_editor: bool,
    pub can_save: bool,
    pub has_session: bool,
    pub is_executing: bool,
}

/// Draws the title bar across `rect`.
pub fn show(
    ui: &mut Ui,
    rect: Rect,
    state: &mut AppState,
    menu: &MenuContext,
    icon: Option<&egui::TextureHandle>,
) {
    let p = Palette::of(ui.ctx());
    // Rounded window: the gradient is drawn rounded on all four corners over a rectangle that
    // reaches one radius below the bar, so only its top corners show (the dock covers the rest).
    let corner = crate::shell::window_frame::radius(ui);
    let gradient_rect = rect.with_max_y(rect.bottom() + f32::from(corner));
    paint_gradient(
        ui.painter(),
        gradient_rect,
        f32::from(corner),
        &title_bar_stops(p),
        1.0,
    );

    // A thin strip in the work session's colour along the bottom edge: always clear where you are.
    // A hairline in the title text's colour above it keeps every colour readable on the
    // gradient, the blue ones included.
    if let Some(active) = crate::workspace::sessions_view::get(ui.ctx()).active() {
        let strip = Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - 3.0),
            rect.right_bottom(),
        );
        ui.painter()
            .rect_filled(strip, CornerRadius::ZERO, p.session_color(active.color));
        ui.painter().hline(
            strip.x_range(),
            strip.top() - 0.5,
            egui::Stroke::new(1.0, p.title_bar_separator()),
        );
    }

    // The whole bar is the drag handle; widgets drawn on top of it take their own clicks first.
    let bar = ui.interact(
        rect,
        ui.scope_id().with("title_bar_drag"),
        Sense::click_and_drag(),
    );
    if bar.double_clicked() {
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if bar.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }

    // The title, centred over the whole bar and ignoring the pointer.
    let title = format!("{}  {}", icons::APP, t("App_Title"));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        title,
        FontId::new(13.0, theme::semibold_family()),
        Palette::of(ui.ctx()).title_bar_fg(),
    );

    let mut content = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    content.add_space(10.0);
    if let Some(icon) = icon {
        content.add(
            egui::Image::new((icon.id(), Vec2::splat(20.0))).corner_radius(CornerRadius::same(5)),
        );
        content.add_space(4.0);
    }
    menus(&mut content, state, menu);

    // Caption buttons on the right edge.
    let buttons_width = 46.0 * 3.0;
    let caption = Rect::from_min_max(
        egui::pos2(rect.right() - buttons_width, rect.top()),
        rect.right_bottom(),
    );
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(caption)
            .layout(Layout::left_to_right(Align::Center)),
    );
    right.spacing_mut().item_spacing.x = 0.0;
    let maximized = right.input(|i| i.viewport().maximized.unwrap_or(false));
    if caption_button(&mut right, icons::MINIMIZE, t("TitleBar_Minimize"), false).clicked() {
        right
            .ctx()
            .send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    let (max_icon, max_tip) = if maximized {
        (icons::RESTORE, t("TitleBar_Restore"))
    } else {
        (icons::MAXIMIZE, t("TitleBar_Maximize"))
    };
    if caption_button(&mut right, max_icon, max_tip, false).clicked() {
        right
            .ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
    if caption_button(&mut right, icons::CLOSE, t("TitleBar_Close"), true).clicked() {
        state.send(AppCommand::Quit);
    }
}

/// `Button.CaptionButton`: 46 × 40, white glyph, translucent white on hover, red for close.
fn caption_button(ui: &mut Ui, icon: &str, tooltip: &str, close: bool) -> egui::Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(46.0, theme::TITLE_BAR_HEIGHT), Sense::click());
    if response.hovered() {
        let fill = if close { p.danger } else { p.caption_hover() };
        // The close button sits in the window's top-right corner and follows its rounding.
        let corner = if close {
            CornerRadius {
                ne: crate::shell::window_frame::radius(ui),
                ..CornerRadius::ZERO
            }
        } else {
            CornerRadius::ZERO
        };
        ui.painter().rect_filled(rect, corner, fill);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(15.0),
        p.title_bar_fg(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tooltip));
    response.on_hover_text(tooltip)
}

fn item(ui: &mut Ui, text: &str, shortcut: Option<&KeyboardShortcut>, enabled: bool) -> bool {
    let mut button = Button::new(text.to_string()).min_size(Vec2::new(220.0, 0.0));
    if let Some(s) = shortcut {
        button =
            button.shortcut_text(RichText::new(gestures::text(&gestures::effective(s))).size(12.0));
    }
    ui.add_enabled(enabled, button).clicked()
}

fn menus(ui: &mut Ui, state: &mut AppState, ctx: &MenuContext) {
    // Only the menu's own headers turn white; the drop-downs keep the theme's colours (popups
    // are drawn with the global style, not this scope's).
    let palette = Palette::of(ui.ctx());
    let hover = palette.title_bar_hover();
    let visuals = &mut ui.style_mut().visuals;
    visuals.override_text_color = Some(palette.title_bar_fg());
    for w in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.noninteractive,
    ] {
        w.weak_bg_fill = Color32::TRANSPARENT;
        w.bg_fill = Color32::TRANSPARENT;
        w.bg_stroke = egui::Stroke::NONE;
    }
    for w in [
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.open,
        &mut visuals.widgets.active,
    ] {
        w.weak_bg_fill = hover;
        w.bg_fill = hover;
        w.bg_stroke = egui::Stroke::NONE;
        w.corner_radius = CornerRadius::same(6);
    }
    ui.spacing_mut().button_padding = Vec2::new(9.0, 5.0);

    egui::MenuBar::new().ui(ui, |ui| {
        ui.menu_button(t("Menu_File"), |ui| {
            reset_menu_style(ui);
            if item(
                ui,
                t("Menu_File_NewQuery"),
                Some(&gestures::NEW_QUERY),
                true,
            ) {
                state.send(AppCommand::NewQuery(Default::default()));
            }
            if item(ui, t("Menu_File_NewVisualQuery"), None, ctx.has_session)
                && let Some(session) = active_or_first_session(state)
            {
                state.send(AppCommand::OpenQueryBuilder {
                    session,
                    node: None,
                });
            }
            if item(ui, t("Menu_File_Open"), Some(&gestures::OPEN_FILE), true) {
                state.send(AppCommand::OpenFile);
            }
            ui.separator();
            if item(
                ui,
                t("Menu_File_Save"),
                Some(&gestures::SAVE_FILE),
                ctx.can_save,
            ) {
                state.send(AppCommand::SaveActive);
            }
            if item(
                ui,
                t("Menu_File_SaveAs"),
                Some(&gestures::SAVE_FILE_AS),
                ctx.can_save,
            ) {
                state.send(AppCommand::SaveActiveAs);
            }
            crate::workspace::menus::file_menu(ui, state, ctx.has_editor);
            ui.separator();
            if item(ui, t("Menu_File_Exit"), None, true) {
                state.send(AppCommand::Quit);
            }
        });

        ui.menu_button(t("Menu_Edit"), |ui| {
            reset_menu_style(ui);
            let e = ctx.has_editor;
            let actions = [
                ("Menu_Edit_Undo", EditorAction::Undo, Some(&gestures::UNDO)),
                ("Menu_Edit_Redo", EditorAction::Redo, Some(&gestures::REDO)),
            ];
            for (key, action, shortcut) in actions {
                if item(ui, t(key), shortcut, e) {
                    state.send(AppCommand::Editor(action));
                }
            }
            ui.separator();
            for (key, action) in [
                ("Menu_Edit_Cut", EditorAction::Cut),
                ("Menu_Edit_Copy", EditorAction::Copy),
                ("Menu_Edit_Paste", EditorAction::Paste),
            ] {
                if item(ui, t(key), None, e) {
                    state.send(AppCommand::Editor(action));
                }
            }
            ui.separator();
            if item(ui, t("Menu_Edit_Find"), Some(&gestures::FIND), e) {
                state.send(AppCommand::Editor(EditorAction::Find));
            }
            if item(ui, t("Menu_Edit_Replace"), Some(&gestures::REPLACE), e) {
                state.send(AppCommand::Editor(EditorAction::Replace));
            }
            if item(ui, t("Menu_Edit_GoToLine"), Some(&gestures::GO_TO_LINE), e) {
                state.send(AppCommand::Editor(EditorAction::GoToLine));
            }
            ui.separator();
            if item(
                ui,
                t("Menu_Edit_ToggleComment"),
                Some(&gestures::TOGGLE_COMMENT),
                e,
            ) {
                state.send(AppCommand::Editor(EditorAction::ToggleComment));
            }
            if item(ui, t("Menu_Edit_UpperCase"), Some(&gestures::UPPER_CASE), e) {
                state.send(AppCommand::Editor(EditorAction::UpperCase));
            }
            if item(ui, t("Menu_Edit_LowerCase"), Some(&gestures::LOWER_CASE), e) {
                state.send(AppCommand::Editor(EditorAction::LowerCase));
            }
        });

        ui.menu_button(t("Menu_View"), |ui| {
            reset_menu_style(ui);
            let tools = [
                ("Menu_View_ObjectExplorer", ToolKind::Explorer),
                ("Menu_View_Connections", ToolKind::Connections),
                ("Menu_View_Sessions", ToolKind::Sessions),
                ("Menu_View_Properties", ToolKind::Properties),
                ("Menu_View_Messages", ToolKind::Messages),
                ("Menu_View_TaskCenter", ToolKind::TaskCenter),
                ("Menu_View_Notifications", ToolKind::Notifications),
                ("Menu_View_QueryHistory", ToolKind::QueryHistory),
            ];
            for (key, kind) in tools {
                if item(ui, &format!("{}  {}", kind.icon(), t(key)), None, true) {
                    state.send(AppCommand::ShowTool(kind));
                }
            }
            ui.menu_button(
                format!("{}  {}", icons::LAYOUT, t("Menu_View_ExplorerLayout")),
                |ui| {
                    reset_menu_style(ui);
                    let current = state.settings.ext.explorer_layout;
                    for layout in gogosql_abstractions::ExplorerLayout::ALL {
                        if ui.radio(current == layout, t(layout.key())).clicked() {
                            state.send(AppCommand::SetExplorerLayout(layout));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if item(ui, t("Menu_View_ExplorerLayout_Choose"), None, true) {
                        state.send(AppCommand::ShowWelcome);
                    }
                },
            );
            ui.separator();
            if item(
                ui,
                &format!("{}  {}", icons::RESET_LAYOUT, t("Menu_View_ResetLayout")),
                Some(&gestures::RESET_LAYOUT),
                true,
            ) {
                state.send(AppCommand::ResetLayout);
            }
            crate::workspace::menus::view_menu(ui, state);
        });

        ui.menu_button(t("Menu_Query"), |ui| {
            reset_menu_style(ui);
            let e = ctx.has_editor;
            if item(ui, t("Menu_Query_Execute"), Some(&gestures::EXECUTE), e) {
                state.send(AppCommand::Execute(ExecuteScope::Default));
            }
            if item(
                ui,
                t("Menu_Query_ExecuteSelection"),
                Some(&gestures::EXECUTE_SELECTION),
                e,
            ) {
                state.send(AppCommand::Execute(ExecuteScope::Selection));
            }
            if item(
                ui,
                t("Menu_Query_ExecuteCurrent"),
                Some(&gestures::EXECUTE_CURRENT),
                e,
            ) {
                state.send(AppCommand::Execute(ExecuteScope::CurrentStatement));
            }
            if item(
                ui,
                t("Menu_Query_ExecuteScript"),
                Some(&gestures::EXECUTE_SCRIPT),
                e,
            ) {
                state.send(AppCommand::Execute(ExecuteScope::Script));
            }
            if item(
                ui,
                t("Menu_Query_Cancel"),
                Some(&gestures::CANCEL_EXECUTION),
                e && ctx.is_executing,
            ) {
                state.send(AppCommand::CancelExecution);
            }
            if item(ui, t("Menu_Query_Explain"), Some(&gestures::EXPLAIN), e) {
                state.send(AppCommand::Explain);
            }
            ui.separator();
            if item(ui, t("Menu_Query_Format"), Some(&gestures::FORMAT), e) {
                state.send(AppCommand::Format);
            }
            crate::workbench::menus::query_menu(ui, state, e);
        });

        ui.menu_button(t("Menu_Database"), |ui| {
            reset_menu_style(ui);
            if item(
                ui,
                t("Menu_Database_NewConnection"),
                Some(&gestures::NEW_CONNECTION),
                true,
            ) {
                state.send(AppCommand::NewConnection);
            }
            if item(ui, t("Menu_Database_Disconnect"), None, ctx.has_session) {
                state.send(AppCommand::DisconnectActive);
            }
            ui.separator();
            if item(ui, t("Menu_Database_Refresh"), None, ctx.has_session) {
                state.send(AppCommand::RefreshExplorer);
            }
            ui.separator();
            // Hidden where the engine cannot list its sessions (SQLite, DuckDB).
            // A general command: disabled, with the reason, where the engine cannot list its
            // sessions (SQLite, DuckDB).
            let monitored =
                active_or_first_session(state).filter(|s| s.provider().activity_query().is_some());
            let response = ui.add_enabled(
                monitored.is_some(),
                Button::new(format!(
                    "{}  {}",
                    icons::MONITOR,
                    t("Menu_Database_ActivityMonitor")
                ))
                .min_size(Vec2::new(220.0, 0.0)),
            );
            let response = if ctx.has_session {
                response.on_disabled_hover_text(t("Admin_NotSupported"))
            } else {
                response
            };
            if response.clicked()
                && let Some(session) = monitored
            {
                ui.close();
                state.send(AppCommand::ActivityMonitor(session));
            }
            if item(
                ui,
                &format!("{}  {}", icons::SERVER, t("Menu_Database_ServerProperties")),
                None,
                ctx.has_session,
            ) && let Some(session) = active_or_first_session(state)
            {
                state.send(AppCommand::ServerProperties(session));
            }
            let log = active_or_first_session(state);
            let has_log = log.as_ref().is_some_and(|s| {
                s.provider()
                    .admin()
                    .view_query(gogosql_data::admin::AdminView::ServerLog)
                    .is_some()
            });
            let response = ui.add_enabled(
                has_log,
                Button::new(format!("{}  {}", icons::LOG, t("Menu_Database_ServerLog")))
                    .min_size(Vec2::new(220.0, 0.0)),
            );
            let response = if ctx.has_session {
                response.on_disabled_hover_text(t("Admin_NotSupported"))
            } else {
                response
            };
            if response.clicked() {
                ui.close();
                if let Some(command) = log.and_then(|s| {
                    crate::admin::explorer_menu::admin_view_command(
                        &s,
                        gogosql_data::admin::AdminView::ServerLog,
                    )
                }) {
                    state.send(command);
                }
            }
            if item(
                ui,
                &format!("{}  {}", icons::DIAGRAM, t("Menu_Database_ErDiagram")),
                None,
                ctx.has_session,
            ) && let Some(session) = active_or_first_session(state)
            {
                state.send(AppCommand::OpenErDiagram {
                    session,
                    scope: crate::commands::ErScope::Schema(None),
                });
            }
            if item(
                ui,
                &format!("{}  {}", icons::DIAGRAM, t("Admin_CompareSchemas")),
                None,
                ctx.has_session,
            ) {
                state.send(AppCommand::ShowOverlay(Box::new(
                    crate::admin::schema_compare::SchemaCompare::from_menu(
                        active_or_first_session(state),
                    ),
                )));
            }
            if item(
                ui,
                &format!("{}  {}", icons::SCRIPT, t("Menu_Database_GenerateScripts")),
                None,
                ctx.has_session,
            ) && let Some(session) = active_or_first_session(state)
            {
                state.send(AppCommand::GenerateScripts {
                    session,
                    scope: None,
                });
            }
            crate::workspace::menus::database_menu(ui, state, ctx.has_session);
            crate::workbench::menus::database_menu(ui, state);
        });

        ui.menu_button(t("Menu_Tools"), |ui| {
            reset_menu_style(ui);
            if item(
                ui,
                &format!("{}  {}", icons::IMPORT, t("Menu_Tools_Import")),
                None,
                true,
            ) {
                state.send(AppCommand::ImportWizard {
                    session: active_or_first_session(state),
                    target: None,
                });
            }
            if item(
                ui,
                &format!("{}  {}", icons::EXPORT, t("Menu_Tools_Export")),
                None,
                true,
            ) {
                state.send(AppCommand::ExportWizard {
                    session: active_or_first_session(state),
                    sources: Vec::new(),
                });
            }
            if item(ui, t("Menu_Tools_ExportHistory"), None, true) {
                state.send(AppCommand::ExportHistory);
            }
            if item(ui, t("Menu_Tools_ImportHistory"), None, true) {
                state.send(AppCommand::ImportHistory);
            }
            ui.separator();
            ui.menu_button(t("Menu_Language"), |ui| {
                let current = gogosql_localization::current_culture();
                for (code, native) in gogosql_localization::supported_cultures() {
                    if crate::widgets::radio(ui, current == *code, *native).clicked() {
                        state.send(AppCommand::SetCulture(code.to_string()));
                        ui.close();
                    }
                }
            });
            ui.separator();
            if item(
                ui,
                &format!("{}  {}", icons::SETTINGS, t("Menu_Tools_Preferences")),
                Some(&gestures::PREFERENCES),
                true,
            ) {
                state.send(AppCommand::ShowPreferences);
            }
            crate::workspace::menus::tools_menu(ui, state);
        });

        ui.menu_button(t("Menu_Help"), |ui| {
            reset_menu_style(ui);
            if item(ui, t("Menu_Help_OpenLogFolder"), None, true) {
                state.send(AppCommand::OpenLogFolder);
            }
            ui.separator();
            if item(ui, t("Menu_Help_Welcome"), None, true) {
                state.send(AppCommand::ShowWelcome);
            }
            if item(ui, t("Menu_Help_CheckForUpdates"), None, true) {
                state.send(AppCommand::Update(crate::commands::UpdateAction::Check {
                    manual: true,
                }));
            }
            if item(ui, t("Menu_Help_About"), None, true) {
                state.send(AppCommand::ShowAbout);
            }
        });
        // The work-session selector sits in the bar right after the menus (the bar takes the
        // whole remaining width, so it cannot follow it).
        crate::workspace::menus::session_switcher(ui, state);
    });
}

/// The drop-downs keep the theme's colours, whatever the bar set for its own headers, and draw
/// their entries without a button frame, as every other menu does.
fn reset_menu_style(ui: &mut Ui) {
    let global = ui.ctx().global_style();
    *ui.style_mut() = (*global).clone();
    ui.style_mut().visuals.button_frame = false;
}

/// The session of the editor in front, else the explorer's, else the first open one.
fn active_or_first_session(state: &AppState) -> Option<std::sync::Arc<gogosql_data::Session>> {
    state
        .active_session
        .and_then(|id| state.find_session(id))
        .or_else(|| state.explorer_session.and_then(|id| state.find_session(id)))
        .or_else(|| state.sessions().first().cloned())
}
