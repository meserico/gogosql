//! The MCP server section of the preferences: the mode (a preset or Custom), the powers it
//! implies (editable in Custom only), the engine-specific destructive powers grouped per engine,
//! the stored-procedure option with its per-engine explanation, then the listener, token and
//! activity log. Self-contained: it edits an [`McpSettings`] and reads the server status.

use crate::i18n::t;
use crate::state::AppState;
use gogosql_abstractions::{McpEngineGroup, McpMode, McpPower, McpSettings};

/// The note shown under "Allow executing write procedures": how writes are blocked per engine.
const PROCEDURE_NOTES: [(&str, &str); 7] = [
    ("SQL Server", "Mcp_ProcNoteSqlServer"),
    ("PostgreSQL", "Mcp_ProcNotePostgreSql"),
    ("MySQL / MariaDB", "Mcp_ProcNoteMySql"),
    ("Oracle", "Mcp_ProcNoteOracle"),
    ("DuckDB", "Mcp_ProcNoteDuckDb"),
    ("SQLite", "Mcp_ProcNoteSqlite"),
    ("ODBC", "Mcp_ProcNoteOdbc"),
];

/// Draws the whole MCP section.
pub fn mcp_settings_ui(ui: &mut egui::Ui, state: &AppState, mcp: &mut McpSettings) {
    let palette = crate::theme::Palette::of(ui.ctx());
    crate::widgets::hint(ui, t("Mcp_Hint"));

    ui.horizontal(|ui| {
        let label = ui.label(t("Mcp_Mode"));
        let mut mode = mcp.mode;
        egui::ComboBox::from_id_salt("mcp_mode")
            .selected_text(t(mode.key()))
            .show_ui(ui, |ui| {
                for m in McpMode::ALL {
                    ui.selectable_value(&mut mode, m, t(m.key()));
                }
            })
            .response
            .labelled_by(label.id);
        if mode != mcp.mode {
            mcp.set_mode(mode);
        }
    });
    if !mcp.enabled() {
        ui.colored_label(palette.ink_muted, t("Mcp_DisabledNote"));
        return;
    }

    ui.add_space(4.0);
    powers_ui(ui, mcp);

    ui.add_space(6.0);
    ui.checkbox(&mut mcp.allow_procedures, t("Mcp_AllowProcedures"));
    crate::accordion::Accordion::new("mcp_proc_note").section(
        ui,
        0,
        t("Mcp_ProcNoteTitle"),
        None,
        |ui| {
            ui.label(egui::RichText::new(t("Mcp_ProcNoteIntro")).color(palette.ink_muted));
            for (engine, key) in PROCEDURE_NOTES {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(engine).strong());
                    ui.label(egui::RichText::new(t(key)).color(palette.ink_muted));
                });
            }
            // What each ODBC driver answered to SQL_MODE_READ_ONLY on its last MCP read.
            for (name, honoured) in gogosql_data::mcp_exec::odbc_read_only_reports() {
                let (key, color) = if honoured {
                    ("Mcp_OdbcReadOnlyHonoured", palette.success)
                } else {
                    ("Mcp_OdbcReadOnlyIgnored", palette.warning)
                };
                ui.colored_label(color, crate::i18n::tf(key, &[&name]));
            }
        },
    );
    if mcp.allow_procedures {
        ui.colored_label(palette.warning, t("Mcp_ProcOnWarning"));
    }

    ui.add_space(6.0);
    crate::widgets::section_header(ui, t("Mcp_Listener"));
    ui.horizontal(|ui| {
        let label = ui.label(t("Mcp_Port"));
        ui.add(egui::DragValue::new(&mut mcp.port).range(1024..=65535))
            .labelled_by(label.id);
    });
    ui.checkbox(&mut mcp.allow_remote, t("Mcp_AllowRemote"));
    ui.horizontal(|ui| {
        let label = ui.label(t("Mcp_MaxRows"));
        ui.add(egui::DragValue::new(&mut mcp.max_rows).range(1..=100_000))
            .labelled_by(label.id);
    });
    ui.horizontal(|ui| {
        let label = ui.label(t("Mcp_AllowedConnectionsPick"));
        allowed_connections_ui(ui, state, mcp).labelled_by(label.id);
    });
    status_ui(ui, state, palette.danger);
}

/// The connections MCP clients may use, picked from the saved ones (none picked allows all).
/// Entries that match no saved connection (an id, or a connection since deleted) stay listed so
/// they can be cleared.
fn allowed_connections_ui(
    ui: &mut egui::Ui,
    state: &AppState,
    mcp: &mut McpSettings,
) -> egui::Response {
    let list = &mut mcp.allowed_connections;
    let caption = match list.len() {
        0 => t("Mcp_AllowedConnectionsAll").to_string(),
        1 => state
            .saved_connections
            .iter()
            .find(|c| c.display_name.eq_ignore_ascii_case(&list[0]))
            .map_or_else(|| list[0].clone(), crate::workspace::connection_name),
        n => crate::i18n::tf("Mcp_AllowedConnectionsCount", &[&n]),
    };
    ui.menu_button(caption, |ui| {
        let orphans: Vec<String> = list
            .iter()
            .filter(|a| {
                !state
                    .saved_connections
                    .iter()
                    .any(|c| c.display_name.eq_ignore_ascii_case(a))
            })
            .cloned()
            .collect();
        // The list stores the real name; the checkbox shows it as privacy mode allows.
        let mut toggle = |ui: &mut egui::Ui, name: &str, shown: &str| {
            let mut on = list.iter().any(|a| a.eq_ignore_ascii_case(name));
            if ui.checkbox(&mut on, shown).changed() {
                if on {
                    list.push(name.to_string());
                } else {
                    list.retain(|a| !a.eq_ignore_ascii_case(name));
                }
            }
        };
        for c in state.saved_connections.iter() {
            toggle(ui, &c.display_name, &crate::workspace::connection_name(c));
        }
        for name in &orphans {
            toggle(ui, name, name);
        }
    })
    .response
}

/// The general powers in a grid, then one collapsible group per engine. Presets show their
/// powers read-only; Custom edits them.
fn powers_ui(ui: &mut egui::Ui, mcp: &mut McpSettings) {
    let custom = mcp.mode == McpMode::Custom;
    let mut powers = mcp.powers();
    crate::widgets::section_header(ui, t("Mcp_PowersTitle"));
    if !custom {
        crate::widgets::hint(ui, t("Mcp_PowersPresetHint"));
    }
    let mut changed = false;
    let mut toggle =
        |ui: &mut egui::Ui, p: McpPower, powers: &mut gogosql_abstractions::McpPowers| {
            let mut on = powers.has(p);
            if ui
                .add_enabled(custom, egui::Checkbox::new(&mut on, t(p.key())))
                .changed()
            {
                powers.set(p, on);
                changed = true;
            }
        };
    // As many columns as fit: a fixed three would push the card past the dialog's edge.
    const COLUMN_WIDTH: f32 = 280.0;
    let columns = ((ui.available_width() / COLUMN_WIDTH) as usize).clamp(1, 3);
    egui::Grid::new("mcp_powers")
        .num_columns(columns)
        .spacing([16.0, 2.0])
        .show(ui, |ui| {
            for (i, p) in McpPower::ALL
                .iter()
                .filter(|p| p.engine().is_none())
                .enumerate()
            {
                toggle(ui, *p, &mut powers);
                if i % columns == columns - 1 {
                    ui.end_row();
                }
            }
        });
    ui.add_space(4.0);
    ui.label(egui::RichText::new(t("Mcp_EnginePowers")).strong());
    // One accordion for every engine: opening one closes the other.
    let engines = crate::accordion::Accordion::new("mcp_engines");
    for group in McpEngineGroup::ALL {
        let of_group: Vec<McpPower> = McpPower::ALL
            .iter()
            .copied()
            .filter(|p| p.engine() == Some(group))
            .collect();
        let granted = of_group.iter().filter(|p| powers.has(**p)).count();
        let badge = format!("{granted}/{}", of_group.len());
        engines.section(ui, group.label(), group.label(), Some(&badge), |ui| {
            for p in of_group {
                toggle(ui, p, &mut powers);
            }
        });
    }
    if changed && custom {
        mcp.custom_powers = powers;
    }
}

fn status_ui(ui: &mut egui::Ui, state: &AppState, danger: egui::Color32) {
    use super::mcp;
    match mcp::status() {
        Some(Ok(address)) => {
            ui.horizontal(|ui| {
                ui.label(t("Mcp_Address"));
                ui.monospace(&address);
            });
        }
        Some(Err(e)) => {
            ui.colored_label(danger, e);
        }
        None => {}
    }
    ui.horizontal(|ui| {
        let token = mcp::current_token();
        if ui
            .add_enabled(token.is_some(), egui::Button::new(t("Mcp_CopyToken")))
            .clicked()
            && let Some(token) = token
        {
            ui.ctx().copy_text(token);
        }
        let regeneration = mcp::token_regeneration();
        let writing = matches!(regeneration, Some(None));
        if ui
            .add_enabled(!writing, egui::Button::new(t("Mcp_NewToken")))
            .clicked()
        {
            mcp::regenerate_token(state, ui.ctx());
        }
        match regeneration {
            Some(Some(Ok(()))) => {
                ui.label(t("Mcp_TokenReplaced"));
            }
            Some(Some(Err(e))) => {
                ui.colored_label(danger, e);
            }
            Some(None) => {
                ui.spinner();
            }
            None => {}
        }
    });
    let lines = activity_lines(ui.ctx(), state);
    let title = crate::i18n::tf_strings("Mcp_Activity", &[mcp::log_len().to_string()]);
    crate::accordion::Accordion::new("mcp_activity").section(ui, 0, &title, None, |ui| {
        let row = ui.text_style_height(&egui::TextStyle::Small);
        egui::ScrollArea::vertical().max_height(200.0).show_rows(
            ui,
            row,
            lines.len(),
            |ui, range| {
                for line in &lines[range] {
                    ui.label(egui::RichText::new(line).monospace().small());
                }
            },
        );
    });
}

/// What the cached activity lines were built from.
type ActivityKey = ((usize, u64), bool, crate::state::SessionsKey);

/// The activity log as shown, newest first: rebuilt only when the log, privacy mode or the open
/// sessions (whose names the redaction masks) changed, never per frame.
fn activity_lines(ctx: &egui::Context, state: &AppState) -> std::sync::Arc<Vec<String>> {
    use super::mcp;
    let id = egui::Id::unique("gogosql_mcp_activity_lines");
    let key: ActivityKey = (
        mcp::log_revision(),
        crate::workspace::privacy(state),
        state.sessions_key(),
    );
    if let Some((at, lines)) =
        ctx.data(|d| d.get_temp::<(ActivityKey, std::sync::Arc<Vec<String>>)>(id))
        && at == key
    {
        return lines;
    }
    let mut lines = Vec::new();
    mcp::visit_log(100, |e| {
        // Privacy mode masks the client's address and the connection names the client sent,
        // as the approval window does.
        lines.push(format!(
            "{}  {}  {}  {}  → {}",
            e.at.format("%H:%M:%S"),
            crate::workspace::private_text(state, &e.peer),
            e.tool,
            crate::workspace::redact_sessions(state, &e.detail).replace('\n', " "),
            crate::workspace::redact_sessions(state, &e.outcome)
        ));
    });
    let lines = std::sync::Arc::new(lines);
    ctx.data_mut(|d| d.insert_temp(id, (key, lines.clone())));
    lines
}
