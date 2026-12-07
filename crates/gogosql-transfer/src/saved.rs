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

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect()
}

/// `{table}`, `{connection}`, `{date}`, `{time}` and `{timestamp}` in a destination.
pub fn expand_destination(template: &str, table: &str, connection: &str) -> String {
    if !template.contains('{') {
        return template.to_string();
    }
    let now = chrono::Local::now();
    template
        .replace("{table}", &sanitize(table))
        .replace("{connection}", &sanitize(connection))
        .replace("{date}", &now.format("%Y-%m-%d").to_string())
        .replace("{time}", &now.format("%H%M%S").to_string())
        .replace("{timestamp}", &now.format("%Y%m%d-%H%M%S").to_string())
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
    let first = entry
        .objects
        .first()
        .map(|o| o.name.clone())
        .unwrap_or_else(|| "export".into());
    let destination = expand_destination(&entry.destination_path, &first, &connection);
    if entry.content != ExportContent::Data {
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
        return Ok(format!(
            "{} object(s) scripted to {}",
            result.scripted_count(),
            result.destination_path.display()
        ));
    }
    let format = entry
        .format_id
        .as_deref()
        .and_then(|id| service.registry().find(id))
        .ok_or_else(|| GgsError::other("The export's format is not available."))?;
    let mut options = format.create_options();
    options.apply_map(&entry.format_settings);
    let sources: Vec<ExportSource> = match &entry.query {
        Some(sql) if !sql.trim().is_empty() => vec![ExportSource::Query {
            sql: sql.clone(),
            display_name: "query".into(),
        }],
        _ => entry
            .objects
            .iter()
            .map(|o| ExportSource::Table {
                qualified_name: o.qualified_name.clone(),
                display_name: o.name.clone(),
            })
            .collect(),
    };
    let max_rows = entry.max_rows as usize;
    if sources.len() == 1 {
        let mut request = ExportRequest::new(sources[0].clone(), format, destination.as_str());
        request.options = options;
        request.max_rows = max_rows;
        let result = service.export(session, &request, context, cancel)?;
        return Ok(format!(
            "{} row(s) written to {}",
            result.row_count,
            result.destination_path.display()
        ));
    }
    let mut request = ExportBatchRequest::new(sources, format, entry.destination_path.trim());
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
    Ok(format!(
        "{} object(s), {} row(s) written to {} ({} failed)",
        result.exported_count(),
        result.row_count(),
        result.destination_path.display(),
        result.failed_count()
    ))
}
