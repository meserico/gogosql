# Execution plans and performance

See how the engine runs a statement, find the operators that cost the most, compare a plan with
an earlier one and measure each run from the client. On SQL Server, Query Store shows regressed
and expensive queries and lets you force a plan.

## Explain and explain analyze

Show the plan the engine would use, or run the statement and show what really happened.

- **Where:** Query > Explain query (Ctrl+L); editor More menu > Explain analyze (runs the
  statement), shown only on engines that can run it (also in Open anything, Ctrl+P);
  editor header menu > Explain options.
- **How:**
  - Explain shows the estimated plan; the statement is not run.
  - Explain analyze runs the statement and shows actual rows, time and loops.
  - Explain options: BUFFERS, VERBOSE, SETTINGS, WAL (remembered).
- **Engines:** plans on PostgreSQL, SQL Server, MySQL/MariaDB, Oracle, SQLite and DuckDB; explain
  analyze on all of them except SQLite (on MariaDB through its own `ANALYZE FORMAT=JSON`, read
  into the plan tree with each operator's estimated and actual rows, loops and time). Explain options apply where the engine has them.
- **Notes:** explain analyze really executes the statement, including its writes, so it meets the
  connection's safety rules as running it does: blocks, the confirmation of writes (whose "Run
  anyway" explains it again) and, on a read-only connection, the refusal of anything not known to
  only read (`GGS-RO-0001`), on every engine. It follows the transaction rules of running too: in
  manual-commit mode a write that is analyzed opens the transaction first and stays pending (with
  the pending indicator) until you commit or roll back, and with a transaction of your own open it
  runs inside it. Cancel
  Execution (Shift+F5) stops an explain, and the **Statement timeout** of Preferences bounds it as
  it bounds a query. A plan-mode switch (SQL Server's `SHOWPLAN_XML` and `STATISTICS XML`) is
  always turned off afterwards, even after a failure or Stop, within a bounded time. On SQL Server an
  analyzed query keeps only the first row of each of its own results (the rest is read and
  dropped), so analyzing a large query does not hold its rows in memory; statements nested in an
  IF or a procedure are drawn under the statement that holds them. A plain
  Explain never runs anything: on PostgreSQL a text the server reads as several statements (for
  example under `standard_conforming_strings = off`) is refused with "Only one statement can be
  explained: the server reads this text as several statements." (`GGS-PG-0002`) rather than run.

## Plan views

The plan opens in a Plan tab of the results area with several views.

- **How:**

  | View | Shows |
  |---|---|
  | Table | exclusive and inclusive time or cost, estimated vs actual rows, loops |
  | Tree | the operator tree |
  | Diagram | operator boxes joined from the root down, the costliest in warmer colours |
  | Flame graph | top operations, width by time (or by cost when the plan was not run) |
  | Text | the engine's own plan text |

- In the Table view each operator takes one row, its operation indented by its depth in the
  tree with the engine's detail beside it (cut short with "…" when the column is narrow); rows
  are shaded by their share of time, and estimate errors are flagged at 10×, 100× and 1000×.
- The header shows planning and execution time when the engine reports them.
- In the Diagram view "Highlight heaviest path" (on by default) outlines in red the root-to-leaf
  chain whose operators cost the most: own time when the plan was run, own cost otherwise.
  "Export SVG…" saves the diagram as it is shown (palette and highlighted path included) to an
  SVG file, written as a background task shown in the Task Center; hovering a box in the file
  shows the operator and its detail.
- The diagram, the flame graph, the Table view's lines and the Compare totals are worked out once
  per plan, and the diagram paints only the operators in view, so large plans (thousands of
  operators) scroll and zoom without delay. Text in the SVG that XML cannot carry (control
  characters) is replaced, so the file always opens; the figures under each operator (time, cost, rows,
  share) are written in the interface language.

## Copy and open the native plan

- **Where:** Plan tab menu.
- **How:** "Copy plan text"; "Copy the engine's plan (JSON/XML)"; "Open the engine's plan in an
  editor".

## Pin and compare plans

- **Where:** Plan tab > Pin for comparison; a later plan > Compare with.
- **How:** pin a plan, change the query or indexes, explain again and compare the two side by
  side. "Forget pinned plans" clears them (in every result pane: a pane comparing goes back to
  its table). Up to ten plans stay pinned; each keeps its own identity, so a plan pinned after
  others were forgotten never shows their totals.

## Client statistics

Measures of each run taken by the client.

- **Where:** Query > Client statistics.
- **How:** total time, server time, statements, result sets, rows read and affected, round trips,
  bytes received (approx.) and errors for the last runs side by side, with their average.

## Query Store

SQL Server's Query Store in its own tab.

- **Where:** object explorer, context menu of a SQL Server connection or database > Query
  Store (also in Open anything while a SQL Server connection is active).
- **How:**
  - Views: Regressed queries, Top resource consumers, Forced plans, over the "Last hours".
  - Metric: Duration, CPU, Logical reads or Executions.
  - Pick a query to see "Plans of query N" with their runtime statistics; "Show plan" opens it in
    the plan views.
    Picking another query (or plan) cancels the reads started for the previous one, so its
    plans never show under the new query.
  - "Force plan" / "Unforce plan" after confirmation.
- **Engines:** SQL Server with Query Store enabled.
- **Notes:** a confirmed force or unforce runs only on the connection it was asked on: when the
  connection changed meanwhile nothing runs ("The connection changed before the plan change was
  confirmed…"). The tab is kept by work sessions with its view, metric and hours. Forcing is
  refused on read-only connections; on a Production connection you must
  confirm "I understand that … is a Production connection".
