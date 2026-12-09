//! Schema documentation: one self-contained HTML page listing
//! every table of a schema with its columns, keys, indexes and foreign keys (linked to the tables
//! they reference). The page is written to the user data folder's `docs` directory and opened in
//! the browser.

use super::explorer_menu::collect_tables;
use super::loader::LoadThen;
use crate::commands::AppCommand;
use crate::i18n::t;
use crate::theme::{PRINT as P, css};
use gogosql_abstractions::{GgsError, MetadataNode, NotificationSeverity, TableDefinition};
use gogosql_data::Session;
use std::sync::Arc;

use gogosql_transfer::formats::html::escape_html as esc;

/// The anchor of table `i`: its position keeps two names that sanitize alike apart; the
/// sanitized schema and name follow for a readable link.
fn anchor(i: usize, t: &TableDefinition) -> String {
    format!("t{i}-{}-{}", t.schema_name.as_deref().unwrap_or(""), t.name)
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_")
}

/// The table a foreign key references, matched on schema and name: a key without a schema
/// stays in its own table's schema.
fn referenced<'a>(
    tables: &'a [TableDefinition],
    owner: &TableDefinition,
    fk: &gogosql_abstractions::ForeignKeyDefinition,
) -> Option<(usize, &'a TableDefinition)> {
    let schema = fk
        .referenced_schema
        .as_deref()
        .or(owner.schema_name.as_deref());
    tables
        .iter()
        .enumerate()
        .find(|(_, x)| x.name == fk.referenced_table && x.schema_name.as_deref() == schema)
}

/// A table's name as the page shows it: `schema.name` when the schema is known.
fn shown(t: &TableDefinition) -> String {
    match t.schema_name.as_deref().filter(|s| !s.is_empty()) {
        Some(schema) => format!("{schema}.{}", t.name),
        None => t.name.clone(),
    }
}

/// A table's opening tag and its header row, the captions escaped.
fn header_row(captions: &[String]) -> String {
    let mut row = String::from("<table><tr>");
    for c in captions {
        row.push_str("<th>");
        row.push_str(&esc(c));
        row.push_str("</th>");
    }
    row.push_str("</tr>");
    row
}

/// The HTML page for the tables.
pub fn render(title: &str, tables: &[TableDefinition]) -> String {
    let mut h = String::new();
    h.push_str("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>");
    h.push_str(&esc(title));
    h.push_str(&format!(
        "</title><style>body{{font-family:system-ui,sans-serif;margin:2rem;color:{text}}}h1{{color:{accent}}}h2{{border-bottom:2px solid {header};padding-bottom:.25rem;margin-top:2.5rem}}table{{border-collapse:collapse;width:100%;margin:.5rem 0 1rem}}th,td{{border:1px solid {border};padding:.35rem .6rem;text-align:left;font-size:.9rem}}th{{background:{header}}}code{{background:{code};padding:0 .25rem;border-radius:4px}}.pk{{color:{pk};font-weight:600}}nav a{{margin-right:.75rem}}</style></head><body>",
        text = css(P.text),
        accent = css(P.accent),
        header = css(P.header),
        border = css(P.border),
        code = css(P.code),
        pk = css(P.primary_key),
    ));
    h.push_str(&format!("<h1>{}</h1>", esc(title)));
    h.push_str(&format!(
        "<p>{} — {}</p><nav>",
        tables.len(),
        chrono::Local::now().format("%Y-%m-%d %H:%M")
    ));
    for (i, t) in tables.iter().enumerate() {
        h.push_str(&format!(
            "<a href=\"#{}\">{}</a>",
            anchor(i, t),
            esc(&shown(t))
        ));
    }
    h.push_str("</nav>");
    for (i, t) in tables.iter().enumerate() {
        h.push_str(&format!(
            "<h2 id=\"{}\">{}</h2>",
            anchor(i, t),
            esc(&shown(t))
        ));
        h.push_str(&header_row(&[
            "#".into(),
            crate::i18n::t("Docs_Column").to_string(),
            crate::i18n::t("Docs_Type").to_string(),
            crate::i18n::t("Docs_Null").to_string(),
            crate::i18n::t("Docs_Default").to_string(),
            crate::i18n::t("Docs_Comment").to_string(),
        ]));
        for (i, c) in t.columns.iter().enumerate() {
            h.push_str(&format!(
                "<tr><td>{}</td><td{}>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
                i + 1,
                if c.is_primary_key { " class=\"pk\"" } else { "" },
                esc(&c.name),
                esc(&c.type_name),
                if c.is_nullable { "✓" } else { "" },
                esc(c.default_expression.as_deref().or(c.computed_expression.as_deref()).unwrap_or("")),
                esc(c.comment.as_deref().unwrap_or(""))
            ));
        }
        h.push_str("</table>");
        if !t.indexes.is_empty() {
            h.push_str(&header_row(&[
                crate::i18n::t("Docs_Index").to_string(),
                crate::i18n::t("Docs_Columns").to_string(),
                crate::i18n::t("Docs_Unique").to_string(),
            ]));
            for ix in &t.indexes {
                h.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                    esc(&ix.name),
                    esc(&ix
                        .columns
                        .iter()
                        .map(|c| c.name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")),
                    if ix.is_unique { "✓" } else { "" }
                ));
            }
            h.push_str("</table>");
        }
        if !t.foreign_keys.is_empty() {
            h.push_str(&header_row(&[
                crate::i18n::t("Docs_ForeignKey").to_string(),
                crate::i18n::t("Docs_Columns").to_string(),
                crate::i18n::t("Docs_References").to_string(),
            ]));
            for fk in &t.foreign_keys {
                let reference = match referenced(tables, t, fk) {
                    Some((k, x)) => {
                        format!("<a href=\"#{}\">{}</a>", anchor(k, x), esc(&shown(x)))
                    }
                    None => esc(&fk.referenced_table),
                };
                h.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{reference} ({})</td></tr>",
                    esc(&fk.name),
                    esc(&fk.columns.join(", ")),
                    esc(&fk.referenced_columns.join(", "))
                ));
            }
            h.push_str("</table>");
        }
    }
    h.push_str("</body></html>");
    h
}

/// The page's file name: the title made safe, and the time.
/// How many pages of one title are kept: older ones are removed when a new one is written.
const KEPT_PAGES: usize = 5;

/// The file-name stem of a title's pages.
fn stem(title: &str) -> String {
    title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn file_name(title: &str) -> String {
    format!(
        "{}-{}.html",
        stem(title),
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    )
}

/// Removes the pages of `title` in `dir` beyond the [`KEPT_PAGES`] newest (their names sort
/// by time), so generating the documentation again and again does not pile files up.
fn prune(dir: &std::path::Path, title: &str) {
    let prefix = format!("{}-", stem(title));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut pages: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.strip_prefix(&prefix).is_some_and(|rest| {
                    rest.ends_with(".html")
                        && rest[..rest.len() - 5]
                            .bytes()
                            .all(|b| b.is_ascii_digit() || b == b'-')
                })
            })
        })
        .collect();
    pages.sort();
    let extra = pages.len().saturating_sub(KEPT_PAGES);
    for old in pages.into_iter().take(extra) {
        let _ = std::fs::remove_file(old);
    }
}

/// Reads the tables below `node`, writes the page and opens it.
pub fn generate_command(session: &Arc<Session>, node: &MetadataNode) -> AppCommand {
    let s = session.clone();
    let n = node.clone();
    let title = format!(
        "{} — {}",
        crate::workspace::connection_name(session.descriptor()),
        node.name
    );
    LoadThen::new(
        session,
        t("Admin_HtmlDocs"),
        move |cancel| {
            let mut defs = Vec::new();
            for table in collect_tables(&s, &n, cancel)? {
                cancel.check()?;
                if let Some(d) = s.table_definition(&table)? {
                    defs.push(d);
                }
            }
            if defs.is_empty() {
                return Err(GgsError::detailed(
                    gogosql_abstractions::ErrorDetail::new("Admin_NoTables").code("GGS-ADM-0104"),
                ));
            }
            Ok((title.clone(), render(&title, &defs)))
        },
        move |(title, html), state| {
            // Written on the task service: a large page never stalls a frame.
            let dir = state.paths.user_data_dir().join("docs");
            let notifications = state.notifications.clone();
            let descriptor = gogosql_abstractions::BackgroundTaskDescriptor::new("Admin_HtmlDocs")
                .category(gogosql_abstractions::BackgroundTaskCategory::Export);
            state
                .spawn(descriptor, move |_, _| {
                    let path = dir.join(file_name(&title));
                    let notification =
                        match gogosql_persistence::write_atomic(&path, html.as_bytes()) {
                            Ok(()) => {
                                prune(&dir, &title);
                                super::open_path(&path);
                                crate::state::simple_notification(
                                    NotificationSeverity::Success,
                                    "Admin_HtmlDocs",
                                    Some("Admin_SavedTo"),
                                    &[path.display().to_string()],
                                )
                            }
                            Err(e) => crate::state::simple_notification(
                                NotificationSeverity::Error,
                                "Admin_HtmlDocs",
                                Some("Admin_SaveFailed"),
                                &[e.to_string()],
                            ),
                        };
                    notifications.notify(notification);
                    Ok(())
                })
                .detach();
        },
    )
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ForeignKeyDefinition;

    fn table(schema: &str, name: &str) -> TableDefinition {
        TableDefinition {
            name: name.into(),
            schema_name: Some(schema.into()),
            ..TableDefinition::default()
        }
    }

    #[test]
    fn links_follow_schema_and_name() {
        let mut child = table("b", "child");
        child.foreign_keys.push(ForeignKeyDefinition {
            name: "fk".into(),
            original_name: None,
            columns: vec!["p".into()],
            referenced_schema: Some("b".into()),
            referenced_table: "parent".into(),
            referenced_columns: vec!["id".into()],
            on_delete: Default::default(),
            on_update: Default::default(),
            deferral: Default::default(),
            match_kind: Default::default(),
        });
        let tables = [
            table("a", "parent"),
            table("b", "parent"),
            child,
            table("a", "x-y"),
            table("a", "x_y"),
        ];
        let (k, _) = referenced(&tables, &tables[2], &tables[2].foreign_keys[0]).unwrap();
        assert_eq!(k, 1);
        let html = render("t", &tables);
        assert!(html.contains(&format!("href=\"#{}\"", anchor(1, &tables[1]))));
        assert_ne!(anchor(3, &tables[3]), anchor(4, &tables[4]));
    }

    #[test]
    fn only_the_newest_pages_of_a_title_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..8 {
            let name = format!("{}-2026010{i}-000000.html", stem("db — s"));
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        std::fs::write(dir.path().join("other-20260101-000000.html"), "x").unwrap();
        prune(dir.path(), "db — s");
        let left = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(left, KEPT_PAGES + 1);
        assert!(
            dir.path()
                .join(format!("{}-20260107-000000.html", stem("db — s")))
                .exists()
        );
    }
}
