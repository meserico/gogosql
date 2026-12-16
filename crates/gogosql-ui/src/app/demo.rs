//! A scripted run for documentation screenshots, off unless `GOGOSQL_DEMO` is set:
//!
//! * `GOGOSQL_DEMO` — the scenario: `main`, `editor`, `preferences`, `connection`, `export`,
//!   `import`, `history`, `designer`, `newtable`, `view`, `builder`, `er`, `server`, `generate`,
//!   `newview`, `activity`, `find`, `properties` (a table clicked in the explorer), `menu` (its
//!   context menu), `data` (its rows in the data editor), `sessions` (the work sessions page with
//!   three sample sessions);
//! * `GOGOSQL_DEMO_DB` — a SQLite file to open (never saved as a connection);
//! * `GOGOSQL_DEMO_OUT` — where the PNG of the window goes; the app closes once it is written;
//! * `GOGOSQL_DEMO_THEME` — `dark` or `light` (default: the system's);
//! * `GOGOSQL_DEMO_LANG` — the culture (default `en`).
//!
//! Use it together with `GOGOSQL_DATA_DIR`, so settings and stores live in a throwaway folder.
//! The connection and the catalogue reads run as a background task; a run that has not written
//! its picture after [`DEADLINE_SECONDS`] prints why and exits with a failure code, so the
//! screenshot script never waits forever.

use super::GoGoSqlApp;
use crate::commands::{AppCommand, ErScope};
use crate::documents::query_builder::{QueryBuilderDocument, QueryDesign};
use gogosql_abstractions::{ConnectionDescriptor, MetadataNode, ProviderId};
use gogosql_data::Session;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

pub(super) struct Demo {
    scenario: String,
    database: Option<String>,
    output: PathBuf,
    started: Option<f64>,
    /// When the run began, for [`DEADLINE_SECONDS`].
    began: Option<f64>,
    /// The connection and the catalogue reads, off the interface thread.
    preparing: Option<crate::tasks::Pending<Prepared>>,
    session: Option<Arc<Session>>,
    shot: Option<Receiver<Arc<egui::ColorImage>>>,
    done: bool,
    /// Input the scenario plays, one batch per frame (a press and its release land in
    /// different frames, as a real click does).
    events: std::collections::VecDeque<Vec<egui::Event>>,
    /// The scripted steps already played (find bar, typing, clicks).
    played: u8,
    /// When the last step was played, in seconds from the start.
    last_step: f64,
}

/// The longest a run may take before it gives up with a failure code.
const DEADLINE_SECONDS: f64 = 30.0;

/// What the scenario needs from the database, read on a background task: the session, its
/// tables by lowercase name, and the definitions the query builder scenario draws.
struct Prepared {
    session: Arc<Session>,
    tables: std::collections::HashMap<String, MetadataNode>,
    definitions: std::collections::HashMap<String, gogosql_abstractions::TableDefinition>,
}

/// The tables the query builder scenario puts on its canvas.
const BUILDER_TABLES: [&str; 3] = ["customers", "orders", "order_lines"];

/// The explorer row the scenarios click.
const DEMO_TABLE: &str = "customers";

/// The query the editor scenarios show.
const DEMO_SQL: &str = "-- Orders per customer\nSELECT c.name, c.city, COUNT(o.id) AS orders\n\
                        FROM customers c\nLEFT JOIN orders o ON o.customer_id = c.id\n\
                        GROUP BY c.name, c.city\nORDER BY orders DESC;";

/// The window of the pictures: wide enough for every document to show whole between the panels.
const WINDOW: [f32; 2] = [1840.0, 1080.0];

/// The size of the window in a run that takes a picture.
pub(crate) fn window_size() -> Option<[f32; 2]> {
    std::env::var_os("GOGOSQL_DEMO").map(|_| WINDOW)
}

/// A script with several results, shown one under the other.
const DEMO_SCRIPT: &str = "SELECT id, name, city FROM customers WHERE city = 'Milano';
UPDATE orders SET status = 'shipped' WHERE id = 1;
-- title: Orders per status
SELECT status, COUNT(*) AS orders FROM orders GROUP BY status;
SELECT * FROM products;";

impl Demo {
    /// Whether this run photographs the sessions page (the others start inside a session).
    pub(super) fn shows_sessions(&self) -> bool {
        self.scenario == "sessions"
    }

    pub(super) fn from_env() -> Option<Self> {
        let scenario = std::env::var("GOGOSQL_DEMO").ok()?;
        // The documentation is in English whatever the machine's language; set before the work
        // sessions load, so the first session is named in that language too.
        gogosql_localization::set_culture(
            &std::env::var("GOGOSQL_DEMO_LANG").unwrap_or_else(|_| "en".into()),
        );
        let output = std::env::var("GOGOSQL_DEMO_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(format!("{scenario}.png")));
        Some(Self {
            scenario,
            database: std::env::var("GOGOSQL_DEMO_DB").ok(),
            output,
            started: None,
            began: None,
            preparing: None,
            session: None,
            shot: None,
            done: false,
            events: Default::default(),
            played: 0,
            last_step: 0.0,
        })
    }

    /// Connects and reads the catalogue on a background task; for the `history` scenario it
    /// also writes two exports of the demo connection into the (throwaway) export history.
    fn prepare(
        app: &GoGoSqlApp,
        descriptor: ConnectionDescriptor,
        builder: bool,
        history: bool,
    ) -> crate::tasks::Pending<Prepared> {
        let connections = app.state.connections.clone();
        let exports = app.state.stores.exports();
        let task = gogosql_abstractions::BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(gogosql_abstractions::BackgroundTaskCategory::Metadata);
        app.state.spawn(task, move |_, cancel| {
            let session = connections.connect(&descriptor, cancel)?;
            if history {
                for (name, format, rows) in [("orders", "xlsx", 1250), ("customers", "csv", 84)] {
                    exports.add(gogosql_abstractions::ExportHistoryEntry {
                        id: uuid::Uuid::new_v4(),
                        connection_id: descriptor.id,
                        connection_name: descriptor.display_name.clone(),
                        objects: vec![gogosql_abstractions::ExportedObject {
                            name: name.into(),
                            schema_name: None,
                            kind: "Table".into(),
                            qualified_name: name.into(),
                        }],
                        format_id: Some(format.into()),
                        destination_path: format!("~/exports/{name}.{format}"),
                        row_count: rows,
                        exported_at: Some(chrono::Utc::now()),
                        ..Default::default()
                    })?;
                }
            }
            let tables: std::collections::HashMap<String, MetadataNode> =
                crate::documents::canvas::collect_tables(&session, None, cancel)?
                    .into_iter()
                    .map(|n| (n.name.to_lowercase(), n))
                    .collect();
            let mut definitions = std::collections::HashMap::new();
            if builder {
                for name in BUILDER_TABLES {
                    if let Some(node) = tables.get(name)
                        && let Some(d) = session.table_definition(node)?
                    {
                        definitions.insert(name.to_string(), d);
                    }
                }
            }
            Ok(Prepared {
                session,
                tables,
                definitions,
            })
        })
    }

    fn start(&mut self, app: &mut GoGoSqlApp, ctx: &egui::Context) {
        match std::env::var("GOGOSQL_DEMO_THEME").as_deref() {
            Ok("dark") => ctx.set_theme(egui::ThemePreference::Dark),
            Ok("light") => ctx.set_theme(egui::ThemePreference::Light),
            _ => {}
        }
        if let Some(path) = &self.database {
            let mut descriptor = ConnectionDescriptor {
                id: uuid::Uuid::new_v4(),
                display_name: "Demo shop".into(),
                provider_id: ProviderId::new("sqlite"),
                parameters: Default::default(),
                environment: Default::default(),
                is_read_only: false,
            };
            descriptor
                .parameters
                .insert("DataSource".into(), path.clone());
            if self.scenario != "sessions" {
                self.preparing = Some(Self::prepare(
                    app,
                    descriptor,
                    self.scenario == "builder",
                    self.scenario == "history",
                ));
            }
        }
        if self.scenario == "sessions" {
            super::work::demo_sessions(app);
        }
    }

    /// The saved connections of the welcome page's picture; nothing writes them to disk.
    fn sample_connections() -> Vec<gogosql_abstractions::ConnectionDescriptor> {
        use gogosql_abstractions::ConnectionEnvironment as E;
        [
            ("Shop", "postgresql", E::Production),
            ("Shop (staging)", "postgresql", E::Staging),
            ("Warehouse", "sqlserver", E::Development),
            ("Analytics", "mysql", E::Development),
        ]
        .map(
            |(name, provider, environment)| gogosql_abstractions::ConnectionDescriptor {
                id: uuid::Uuid::new_v4(),
                display_name: name.into(),
                provider_id: gogosql_abstractions::ProviderId::new(provider),
                parameters: Default::default(),
                environment,
                is_read_only: false,
            },
        )
        .into()
    }

    /// Opens what the scenario shows, once its session and tables are read.
    fn launch(&mut self, app: &mut GoGoSqlApp, prepared: Prepared) {
        let Prepared {
            session,
            tables,
            definitions,
        } = prepared;
        app.dispatch(AppCommand::Connected {
            session: session.clone(),
            open_editor: false,
        });
        self.session = Some(session.clone());
        let node = |name: &str| tables.get(&name.to_lowercase()).cloned();
        let command = match self.scenario.as_str() {
            "main" => {
                app.state.set_saved_connections(Self::sample_connections());
                None
            }
            "editor" => Some(
                crate::commands::EditorRequest {
                    session: Some(session.clone()),
                    sql: Some(DEMO_SQL.into()),
                    run: true,
                    ..Default::default()
                }
                .into_command(),
            ),
            "stacked" => {
                app.state.settings.ext.stack_results = true;
                let request = crate::commands::EditorRequest {
                    session: Some(session.clone()),
                    sql: Some(DEMO_SCRIPT.into()),
                    run: true,
                    ..Default::default()
                };
                Some(request.into_command())
            }
            "find" | "properties" | "menu" => Some(
                crate::commands::EditorRequest {
                    session: Some(session.clone()),
                    sql: Some(DEMO_SQL.into()),
                    run: self.scenario != "find",
                    ..Default::default()
                }
                .into_command(),
            ),
            "data" => node(DEMO_TABLE).map(|node| AppCommand::OpenDataEditor {
                session: session.clone(),
                node,
            }),
            "preferences" => Some(AppCommand::ShowPreferences),
            "layouts" => {
                let saved = ["Two monitors", "Writing queries"].map(|name| {
                    gogosql_abstractions::PanelLayout {
                        name: name.into(),
                        dock: String::new(),
                    }
                });
                app.state.settings.ext.panel_layouts.extend(saved);
                Some(AppCommand::PanelLayout(
                    crate::commands::PanelLayoutAction::Manage,
                ))
            }
            "connection" => Some(AppCommand::NewConnection),
            "export" => Some(AppCommand::ExportWizard {
                session: Some(session.clone()),
                sources: Vec::new(),
            }),
            "import" => Some(AppCommand::ImportWizard {
                session: Some(session.clone()),
                target: None,
            }),
            "history" => Some(AppCommand::ShowOverlay(Box::new(
                crate::overlays::export_wizard::ExportWizard::new(
                    &app.state,
                    Some(session.clone()),
                )
                .showing_history(),
            ))),
            "designer" => node("orders").map(|node| AppCommand::OpenTableDesigner {
                session: session.clone(),
                node,
                tab: crate::documents::table_designer::DesignerTab::Columns,
            }),
            "view" => node("v_customer_totals").map(|node| AppCommand::OpenViewEditor {
                session: session.clone(),
                node,
            }),
            "er" => Some(AppCommand::OpenErDiagram {
                session: session.clone(),
                scope: ErScope::Schema(None),
            }),
            "newtable" => Some(AppCommand::NewTable {
                session: session.clone(),
                schema: None,
            }),
            "server" => Some(AppCommand::ServerProperties(session.clone())),
            "generate" => Some(AppCommand::GenerateScripts {
                session: session.clone(),
                scope: None,
            }),
            "newview" => Some(AppCommand::NewView {
                session: session.clone(),
                schema: None,
            }),
            "activity" => Some(AppCommand::ActivityMonitor(session.clone())),
            "builder" => {
                let mut design = QueryDesign::new();
                for name in BUILDER_TABLES {
                    if let Some(node) = node(name) {
                        design.add_table(node, definitions.get(name));
                    }
                }
                design.add_join(("t2", "customer_id"), ("t1", "id"));
                design.add_join(("t3", "order_id"), ("t2", "id"));
                design.toggle_column("t1", "name");
                design.toggle_column("t1", "city");
                design.toggle_column("t3", "quantity");
                if let Some(output) = design.outputs.last_mut() {
                    output.aggregate = gogosql_abstractions::AggregateFunction::Sum;
                    output.output_alias = "items".into();
                }
                design.set_sort(0, crate::documents::query_builder::SortDirection::Ascending);
                if let Some(output) = design.outputs.get_mut(1) {
                    output.has_filter = true;
                    output.value = "Milano".into();
                }
                let id = app.ids.next_id();
                let document =
                    QueryBuilderDocument::with_design(&app.state, id, session.clone(), design);
                app.open(Box::new(document));
                None
            }
            _ => None,
        };
        if let Some(command) = command {
            app.dispatch(command);
        }
    }

    /// Gives up: says why, closes the sessions and ends the process with a failure code.
    fn fail(app: &mut GoGoSqlApp, why: &str) -> ! {
        eprintln!("demo failed: {why}");
        app.state.connections.disconnect_all();
        std::process::exit(1);
    }

    /// Hands the scripted input to egui (from the app's raw input hook).
    pub(super) fn inject(&mut self, raw: &mut egui::RawInput) {
        if let Some(batch) = self.events.pop_front() {
            raw.events.extend(batch);
        }
    }

    /// Asks the explorer to act on the row named `name` (1 unfold, 2 select, 0 only locate
    /// it); the row's rect once it has.
    fn explorer_row(&self, ctx: &egui::Context, name: &str, act: u8) -> Option<egui::Rect> {
        let target = egui::Id::unique("ggs_demo_target");
        let rect_id = target.with("rect");
        match ctx.data(|d| d.get_temp::<(String, u8)>(target)) {
            Some((n, 0)) if n == name => ctx.data(|d| d.get_temp::<egui::Rect>(rect_id)),
            Some((n, _)) if n == name => None,
            _ => {
                ctx.data_mut(|d| {
                    d.insert_temp(target, (name.to_string(), act));
                    d.remove::<egui::Rect>(rect_id);
                });
                None
            }
        }
    }

    /// A right click on the explorer row named `name`, in one frame.
    fn right_click_row(&mut self, ctx: &egui::Context, name: &str) -> bool {
        let Some(rect) = self.explorer_row(ctx, name, 0) else {
            return false;
        };
        let pos = egui::pos2(rect.left() + 60.0, rect.center().y);
        let mut batch = vec![egui::Event::PointerMoved(pos)];
        for pressed in [true, false] {
            batch.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        self.events.push_back(batch);
        true
    }

    /// How many scripted steps the scenario plays before the screenshot.
    fn steps(&self) -> u8 {
        match self.scenario.as_str() {
            "find" | "properties" | "data" => 2,
            "menu" => 3,
            _ => 0,
        }
    }

    /// The scripted steps of the interactive scenarios, each once, at its time.
    fn play(&mut self, app: &mut GoGoSqlApp, ctx: &egui::Context, elapsed: f64) {
        let due = |step: u8, at: f64| self.played == step && elapsed > at;
        let done = match self.scenario.as_str() {
            "find" if due(0, 1.0) => {
                app.dispatch(AppCommand::Editor(crate::commands::EditorAction::Find));
                true
            }
            "find" if due(1, 1.6) => {
                self.events
                    .push_back(vec![egui::Event::Text("orders".into())]);
                true
            }
            // Unfold the tables, select one, then right-click it.
            "properties" | "data" | "menu" if due(0, 1.0) => {
                self.explorer_row(ctx, "Tables", 1).is_some()
            }
            "properties" | "data" | "menu" if due(1, 1.6) => {
                self.explorer_row(ctx, DEMO_TABLE, 2).is_some()
            }
            "menu" if due(2, 2.2) => self.right_click_row(ctx, DEMO_TABLE),
            _ => false,
        };
        if done {
            self.played += 1;
            self.last_step = elapsed;
        }
        ctx.request_repaint();
    }

    /// Called every frame; returns once the screenshot is written and the window asked to close.
    pub(super) fn step(&mut self, app: &mut GoGoSqlApp, ctx: &egui::Context) {
        if self.done {
            return;
        }
        let now = ctx.input(|i| i.time);
        let began = *self.began.get_or_insert(now);
        if now - began > DEADLINE_SECONDS {
            Self::fail(
                app,
                &format!(
                    "scenario {} did not finish within {DEADLINE_SECONDS} s",
                    self.scenario
                ),
            );
        }
        if self.began == Some(now) {
            self.start(app, ctx);
            ctx.request_repaint();
            return;
        }
        // The scenario's clock starts once its session is ready.
        if self.preparing.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
            match crate::tasks::take_finished(&mut self.preparing) {
                None => return,
                Some(Ok(prepared)) => self.launch(app, prepared),
                Some(Err(error)) => Self::fail(app, &format!("demo connection failed: {error}")),
            }
        }
        let Some(started) = self.started else {
            self.started = Some(now);
            ctx.request_repaint();
            return;
        };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        self.play(app, ctx, now - started);
        // Long enough for the background reads, the slide-in of dialogs and the toasts.
        // ...and, for a scripted scenario, until its steps are played and drawn.
        let scripted = self.played >= self.steps()
            && self.events.is_empty()
            && (self.steps() == 0 || now - started - self.last_step > 1.0);
        if self.shot.is_none()
            && scripted
            && now - started > 3.5
            && app.state.tasks.active().is_empty()
        {
            let (tx, rx) = channel();
            let repaint = ctx.clone();
            ctx.request_screenshot(move |image| {
                let _ = tx.send(image);
                repaint.request_repaint();
            });
            self.shot = Some(rx);
        }
        if let Some(rx) = &self.shot
            && let Ok(image) = rx.try_recv()
        {
            let bytes: Vec<u8> = image.pixels().iter().flat_map(|c| c.to_array()).collect();
            let [w, h] = image.resolution();
            if let Err(error) = image::save_buffer(
                &self.output,
                &bytes,
                w as u32,
                h as u32,
                image::ExtendedColorType::Rgba8,
            ) {
                eprintln!("demo screenshot failed: {error}");
            }
            self.done = true;
            app.state.connections.disconnect_all();
            app.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
