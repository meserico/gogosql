# Charts, reports and dashboards

Turn query results into pictures and keep the queries you look at often one click away: a chart
beside any result grid, built-in health reports for each engine, your own reports, and
dashboards of tiles that refresh on their own.

## Charts from results

Any result can be drawn as a chart.

- **Where:** "Chart" button in the grid bar (beside Grid and Record view).
- **How:**
  - Kinds: Lines, Bars (grouped or Stacked), Area, Pie, Scatter.
  - Choose the X column and one or more numeric series.
  - Zoom and pan on the X axis; Reset zoom.
  - Export as PNG or Export as SVG (written as a background task shown in the Task center).
- **Notes:** at least one numeric series is needed. Only the X column and the series are
  copied from the rows, again only when the rows shown or the columns charted change; the
  chart is laid out again only when its rows, kind, axes, zoom or size change, and each frame
  reuses the shapes laid out. A chart stays light whatever the rows: lines, areas and bars keep
  about two samples per pixel of the zoomed range (each bucket's lowest and highest value of the
  first series), a scatter at most 5000 points and a pie the 59 largest slices plus one "Other";
  the chart then says "Showing N of M rows: zoom in to see every row" or "N smallest slices
  grouped as Other".

## Chart directive in a script

A comment above a statement makes its result open as a chart on every run.

- **How:** `-- chart: bar x=month y=total,count stacked` (kinds: `line`, `bar`, `area`, `pie`,
  `scatter`). In the chart view, "Save in script" writes the comment for you, above the
  statement that ran (found again by its text when the script was edited since).
- **Notes:** the directive is a comment: the engine never sees it.

## Reports

Ready-made health reports for the connected engine and your own saved reports, shown as a table,
a chart or one value.

- **Where:** Database > Reports.
- **How:**
  - Built-in reports are grouped in folders (Storage, Indexes, Performance, Activity,
    Maintenance, Query Store), for example: database sizes, largest tables, unused indexes,
    missing indexes, cache hit ratio, long-running queries, blocking, waits, index fragmentation,
    tables needing vacuum, top statements. Oracle's tablespace usage converts blocks to
    megabytes with each tablespace's own block size. Load all reads at most 1,000,000 rows into
    the grid; Export writes the whole result.
  - "My reports": New report / Edit report with Name, Folder, the SQL, and "Show as" Table,
    Chart (with a chart directive) or One value. New report always adds a report; Edit report
    on a built-in report saves a copy among your reports. A name already used by another of
    your reports is refused ("A report named … already exists"). Delete is offered only when
    editing one of your saved reports. Choosing another connection stops the report running and
    clears what was shown, so nothing of the old connection is exported or loaded further. Renaming a report keeps its remembered parameter values.
  - Built-in report names and folders follow the interface language.
  - Parameters: a report's SQL can hold `:name`, `?`, `&name` or `${name}`. Running it opens
    "Parameters of <report>", one row per parameter with its value and its kind (Text, Number,
    Raw SQL, NULL); Run replaces them and runs the report. The values are remembered per report
    and fill the window the next time.
  - "Export the report's result…" opens the export wizard on the SQL that ran (parameters
    replaced), to every export format of the wizard (CSV, Excel, JSON, XML, Parquet…). The
    grid's own Export button does the same, and "Load more" reads more rows.
- **Engines:** built-in reports for PostgreSQL, SQL Server, MySQL/MariaDB, Oracle, SQLite and
  DuckDB; the set differs per engine. "Top statements" on PostgreSQL needs pg_stat_statements.

## Dashboards and monitors

A canvas of tiles, each running a query and showing a chart, a small table or one value.

- **Where:** Database > New dashboard; saved dashboards reopen from the Reports page (Open
  dashboard lists the dashboards folder in the background each time the menu opens, with a
  progress bar until the list arrives).
- **How:**
  - The dashboard runs on its own connection: the active one when it is created, or the one
    picked in the toolbar, saved with the dashboard. When it closes the tiles say "This
    dashboard runs on <name>, which is not connected…" and wait for it (or for another pick);
    they never move to whatever connection is active.
  - Add tile / Edit tile / Remove tile; each tile has a title, SQL, a view, a Connection (its own
    or the dashboard's) and can be Full width. A tile pinned to a connection runs only there:
    when that connection is not open it says "This tile runs on <name>, which is not connected"
    and never falls back to another one.
  - A table tile shows its first 200 rows.
  - Refresh: By hand or every 2 s … 5 min; Pause / Resume. A dashboard file with another
    interval opens refreshed by hand.
  - The run shortcuts (F5, Ctrl+Enter…) refresh every tile. The tiles' connections' safety
    rules apply to a refresh as a whole: one confirmation for the tiles that ask. Opening the
    dashboard (or picking its connection) waits for the variables' choices and runs every tile
    once, so it asks once; a variable change runs every tile that names it as one refresh (a variable edited with
    choices from a query runs them once its choices are in, not on OK as well). A
    refresh that is asked about holds the timer with "Auto refresh paused: the run waits for
    your confirmation." and Resume; accepting the confirmation starts the timer again. What was
    accepted is remembered per tile or lane (its connection and statements) until the timer is
    paused or its interval changes: a tick of accepted runs passes without asking, also when a
    slow tile is still running, and a new or changed query asks about itself alone. A refused refresh shows "Auto refresh
    paused: the connection's safety rules refused the run." A report's SQL is checked the same
    way and runs once the confirmation is accepted; a refused report clears the earlier result
    and says "The connection's safety rules do not allow this report's SQL."
  - A single-value tile keeps its recent values and draws them as a sparkline, which makes it a
    live monitor.
  - Variables: "Add variable" puts a drop-down above the tiles. Each has a Name, "Written as"
    (Text, Number, Raw SQL) and its Choices, either a "Fixed list (one per line)" or "From a
    query (first column)" run on the dashboard's connection. Tiles use it in their SQL as
    `${name}` or `:name`; choosing another value runs again every tile that names it. A tile
    whose variable has no value says "Choose a value for <name>". The pencil and the cross beside
    a drop-down edit or remove the variable; the choice made is saved with the dashboard.
    Removing a tile or variable while another is being edited keeps that editor on its own
    entry (it closes when its own entry is removed).
- **Notes:** dashboards are saved as JSON files in the profile's `dashboards` folder. The
  first save names the file after the dashboard (letters, digits, `-` and `_`; `dashboard`
  when nothing is left) and never replaces another dashboard's file: a taken name gets a
  numeric suffix (`Sales_2026_2.json`).

## Monitors across connections

One query run on several connections at once, the results side by side with what differs
highlighted.

- **Where:** Database > New monitor.
- **How:**
  - "Connections (N)" lists the open connections; tick the ones to compare. The first is the
    baseline ("Baseline: the others are compared with this one").
  - Type the query in "Query run on every connection" and press "Run on every connection" (or
    any run shortcut: F5, Ctrl+Enter…, as set in the keyboard preferences); "Every" refreshes it
    on its own (By hand, 2 s … 5 min, the same choices as dashboards), with Pause / Resume.
    The connections' safety rules apply to the run as a whole (see Environments and safety
    rules in connections.md); a refresh that is refused or asked about holds the timer with
    the same "Auto refresh paused: …" line and Resume as dashboards, and an accepted
    confirmation starts it again, asking once per start of the timer.
  - Each connection gets a column with its rows. Cells, rows and columns that differ from the
    baseline are highlighted, and the header says "Same as the baseline" or "N differences"
    (with the baseline's rows missing). Columns are matched by name; rows by position, or by
    their first column with "Match rows by first column" (rows sharing a first-column value
    are paired in order, each baseline row used once). Values are compared in full: binary
    values to their last byte, and NULL never equals empty text.
- **Notes:** up to 1000 rows are read per connection; the cells are formatted once when a
  result arrives and only the rows on screen are drawn. Dashboards and monitors are kept by
  work sessions; a restored monitor adds each connection's column once that connection opens.
