//! Repeatable exports: an export's choices (an [`ExportHistoryEntry`]) run again without the
//! wizard, by hand or by the scheduler.

use crate::service::{
    ExportBatchRequest, ExportErrorPolicy, ExportExistingFilePolicy, ExportRequest,
    ExportScriptRequest, TransferService,
};
use gogosql_abstractions::{
    CancellationToken, ExportContent, ExportHistoryEntry, ExportSource, GgsError, GgsResult,
    MetadataNode, MetadataNodeKind, TaskContext,
};
use gogosql_data::Session;
use gogosql_localization::trf;

/// A name made safe for a file: quotes around it dropped, and the dot replaced with `_` as well,
/// so `dbo.orders` never looks like an extension. The rest of the rule (characters and device
/// names Windows refuses) is [`safe_file_stem`], shared with the files an export names itself.
pub fn sanitize_file_name(name: &str) -> String {
    safe_file_stem(
        name.trim_matches(|c| matches!(c, '"' | '[' | ']' | '`' | ' ')),
        false,
    )
}

/// The one rule for turning a name into a file stem, whatever system the export runs on (a file
/// made on a Mac is as likely to be opened on Windows): the characters Windows refuses and control
/// characters become `_`, leading and trailing dots and spaces go, and a reserved device name
/// (`CON`, `NUL`, `COM1`…) gets a `_` after its device part. `keep_dots` keeps the dots inside the
/// name. The result may be empty; callers choose their own fallback.
pub fn safe_file_stem(name: &str, keep_dots: bool) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "\\/:*?\"<>|".contains(c) || (!keep_dots && c == '.') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut stem = replaced.trim().trim_matches('.').trim().to_string();
    if let Some(at) = reserved_device_name_end(&stem) {
        // After the device part, which is what Windows looks at.
        stem.insert(at, '_');
    }
    stem
}

/// Where the device part of `stem` ends when Windows reserves it for a device (`CON`, `NUL`,
/// `COM1`…), `None` otherwise. The part before the first dot counts, case ignored: `con.orders` is
/// refused as well.
fn reserved_device_name_end(stem: &str) -> Option<usize> {
    let base = stem.split('.').next().unwrap_or_default();
    let upper = base.trim_end().to_ascii_uppercase();
    let reserved = match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            upper.len() == 4
                && matches!(&upper.as_bytes()[..3], b"COM" | b"LPT")
                && matches!(upper.as_bytes()[3], b'1'..=b'9')
        }
    };
    reserved.then_some(base.trim_end().len())
}

/// Expands `{table}`, `{connection}`, `{date}` (yyyy-mm-dd), `{time}` (hhmmss) and `{timestamp}`
/// in a destination. `{table}` is the display name of `source` when it is a table, and nothing
/// for a query or for no source (an export of several objects into a folder or an archive).
pub fn expand_destination(
    template: &str,
    source: Option<&ExportSource>,
    connection: &str,
) -> String {
    let template = template.trim();
    if !template.contains('{') {
        return template.to_string();
    }
    let table = match source {
        Some(ExportSource::Table { display_name, .. }) => sanitize_file_name(display_name),
        _ => String::new(),
    };
    let now = chrono::Local::now();
    template
        .replace("{table}", &table)
        .replace("{connection}", &sanitize_file_name(connection))
        .replace("{date}", &now.format("%Y-%m-%d").to_string())
        .replace("{time}", &now.format("%H%M%S").to_string())
        .replace("{timestamp}", &now.format("%Y%m%d-%H%M%S").to_string())
}

/// Where an export writes, its template expanded: the one place the wizard and saved or scheduled
/// exports decide it, so a repeated export writes where the first one did. A script, or an export
/// of one source, names its file after the first source; an export of several sources writes a
/// folder or an archive, and `{table}` expands to nothing.
pub fn resolve_destination(
    template: &str,
    sources: &[ExportSource],
    script: bool,
    connection: &str,
) -> String {
    let named = (script || sources.len() == 1)
        .then(|| sources.first())
        .flatten();
    expand_destination(template, named, connection)
}

/// The source of a catalogue object exported as data. Its display name is `schema.name` (the
/// name alone without a schema): what `{table}` and the files of a batch are named after.
pub fn table_source(qualified_name: &str, schema: Option<&str>, name: &str) -> ExportSource {
    ExportSource::Table {
        qualified_name: qualified_name.to_string(),
        display_name: match schema.filter(|s| !s.is_empty()) {
            Some(schema) => format!("{schema}.{name}"),
            None => name.to_string(),
        },
    }
}

fn kind_of(text: &str) -> MetadataNodeKind {
    match text {
        "View" => MetadataNodeKind::View,
        "MaterializedView" => MetadataNodeKind::MaterializedView,
        "Procedure" => MetadataNodeKind::Procedure,
        "Function" => MetadataNodeKind::Function,
        "Sequence" => MetadataNodeKind::Sequence,
        "Trigger" => MetadataNodeKind::Trigger,
        _ => MetadataNodeKind::Table,
    }
}

/// Runs the export `entry` describes on `session`; returns a one-line account of what it wrote.
pub fn run_saved_export(
    service: &TransferService,
    session: &Session,
    entry: &ExportHistoryEntry,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
) -> GgsResult<String> {
    let connection = session.descriptor().display_name.clone();
    let script = entry.content != ExportContent::Data;
    let sources: Vec<ExportSource> = match &entry.query {
        Some(sql) if !script && !sql.trim().is_empty() => vec![ExportSource::Query {
            sql: sql.clone(),
            display_name: "query".into(),
        }],
        _ => entry
            .objects
            .iter()
            .map(|o| table_source(&o.qualified_name, o.schema_name.as_deref(), &o.name))
            .collect(),
    };
    let destination = resolve_destination(&entry.destination_path, &sources, script, &connection);
    if script {
        let objects = entry
            .objects
            .iter()
            .map(|o| {
                let mut node =
                    MetadataNode::new(o.qualified_name.clone(), o.name.clone(), kind_of(&o.kind));
                node.qualified_name = Some(o.qualified_name.clone());
                node.schema_name = o.schema_name.clone();
                node
            })
            .collect();
        let mut request = ExportScriptRequest::new(objects, destination.as_str());
        request.include_drop = entry.include_drop;
        request.include_indexes = entry.include_indexes;
        request.include_foreign_keys = entry.include_foreign_keys;
        request.include_data = entry.content == ExportContent::StructureAndData;
        request.max_rows = entry.max_rows as usize;
        let result = service.export_script(session, &request, context, cancel)?;
        return Ok(trf(
            "Transfer_ScriptSummary",
            &[
                result.scripted_count().to_string(),
                result.row_count().to_string(),
                result.destination_path.display().to_string(),
            ],
        ));
    }
    let format = entry
        .format_id
        .as_deref()
        .and_then(|id| service.registry().find(id))
        .ok_or_else(|| GgsError::other("The export's format is not available."))?;
    let mut options = format.create_options();
    options.apply_map(&entry.format_settings);
    let max_rows = entry.max_rows as usize;
    if sources.len() == 1 {
        let mut request = ExportRequest::new(sources[0].clone(), format, destination.as_str());
        request.options = options;
        request.max_rows = max_rows;
        let result = service.export(session, &request, context, cancel)?;
        return Ok(trf(
            "Transfer_ExportSummary",
            &[
                result.row_count.to_string(),
                result.destination_path.display().to_string(),
            ],
        ));
    }
    let mut request = ExportBatchRequest::new(sources, format, destination.as_str());
    request.options = options;
    request.layout = entry.layout;
    request.existing_files = if entry.skip_existing_files {
        ExportExistingFilePolicy::Skip
    } else {
        ExportExistingFilePolicy::Overwrite
    };
    request.error_policy = if entry.continue_on_error {
        ExportErrorPolicy::Continue
    } else {
        ExportErrorPolicy::Stop
    };
    request.max_rows = max_rows;
    let result = service.export_many(session, &request, context, cancel)?;
    let mut summary = trf(
        "Transfer_ExportManySummary",
        &[
            result.exported_count().to_string(),
            result.row_count().to_string(),
            result.destination_path.display().to_string(),
        ],
    );
    if result.failed_count() > 0 {
        summary.push(' ');
        summary.push_str(&trf(
            "Transfer_ExportManyFailed",
            &[result.failed_count().to_string()],
        ));
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_expand_for_one_object_and_for_several() {
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let orders = table_source("[dbo].[orders]", Some("dbo"), "orders");
        assert_eq!(
            expand_destination(" /backup/{date}/{table}.csv ", Some(&orders), "prod"),
            format!("/backup/{date}/dbo_orders.csv")
        );
        // The wizard and a saved export resolve the same path from the same sources.
        assert_eq!(
            resolve_destination("/x/{table}.csv", std::slice::from_ref(&orders), false, "c"),
            "/x/dbo_orders.csv"
        );
        let query = ExportSource::Query {
            sql: "SELECT 1".into(),
            display_name: "query".into(),
        };
        assert_eq!(
            resolve_destination("/x/q{table}.csv", &[query], false, "c"),
            "/x/q.csv"
        );
        assert_eq!(
            resolve_destination("/x/{table}", &[orders.clone(), orders], false, "c"),
            "/x/"
        );
        assert_eq!(sanitize_file_name("con"), "con_");
        assert_eq!(safe_file_stem("a.b", true), "a.b");
        assert_eq!(
            expand_destination("/backup/{connection}-{date}{table}", None, "a/b"),
            format!("/backup/a_b-{date}")
        );
        assert_eq!(expand_destination("/plain", None, "x"), "/plain");
        assert_eq!(sanitize_file_name("[dbo.orders]"), "dbo_orders");
        assert_eq!(sanitize_file_name("a/b:c"), "a_b_c");
    }
}
