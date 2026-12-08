//! Facade: moves rows between a database and a file.
//!
//! Rows travel in batches from a reader to a writer. Every transfer runs on a connection of its
//! own, so a long export never blocks the queries the user runs meanwhile, and every file is
//! written beside its destination as `<file>.<id>.partial` and takes its name only once whole: a
//! failure half-way — a lost connection, a full disk, a cancel — leaves nothing that looks like a
//! result, and a previous file at that path is not destroyed by an export that did not finish.

use crate::endpoint::TransferEndpoint;
use crate::errors::TransferError;
use crate::format::{
    Batches, DataFormat, DataSource, MultiTableDataSink, TableName, TransferContext, io_error,
};
use crate::formats::SqlInsertDataFormat;
use crate::inference::{convert_for_column, infer};
use crate::registry::FormatRegistry;
use crate::text::NEW_LINE;
use gogosql_abstractions::{
    CancellationToken, ColumnMapping, DataColumn, DataRow, DataSchema, DdlScript, ErrorDetail,
    ExportItemOutcome, ExportItemResult, ExportLayout, ExportSource, FormatOptions, GgsError,
    GgsResult, ImportConflictPolicy, ImportErrorPolicy, ImportResult, InferredColumn,
    InferredColumnType, MetadataNode, MetadataNodeKind, RejectedRow, ScriptKind, TableDefinition,
    TaskContext, TaskProgress, Value, ValueKind,
};
use gogosql_data::admin::ObjectAdmin;
use gogosql_data::{CommandOptions, DriverColumn, DriverConnection, DriverResult};
use gogosql_sql::Dialect;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---- requests and results ------------------------------------------------------------------------

/// Everything an export of one source needs.
#[derive(Clone)]
pub struct ExportRequest {
    pub source: ExportSource,
    pub format: Arc<dyn DataFormat>,
    pub options: FormatOptions,
    pub destination_path: PathBuf,
    /// Rows moved per batch.
    pub batch_size: usize,
    /// The most rows to export; zero means all of them.
    pub max_rows: usize,
}

impl ExportRequest {
    pub fn new(
        source: ExportSource,
        format: Arc<dyn DataFormat>,
        destination_path: impl Into<PathBuf>,
    ) -> Self {
        let options = format.create_options();
        Self {
            source,
            format,
            options,
            destination_path: destination_path.into(),
            batch_size: 1_000,
            max_rows: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportResult {
    pub row_count: u64,
    pub destination_path: PathBuf,
    pub elapsed: Duration,
}

/// What to do with a file that is already where an object's file would go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExportExistingFilePolicy {
    #[default]
    Overwrite,
    Skip,
}

/// What to do when one object of an export of several cannot be exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExportErrorPolicy {
    #[default]
    Stop,
    Continue,
}

/// Everything an export of several objects needs.
#[derive(Clone)]
pub struct ExportBatchRequest {
    pub sources: Vec<ExportSource>,
    pub format: Arc<dyn DataFormat>,
    pub options: FormatOptions,
    /// The folder for [`ExportLayout::FilePerObjectInFolder`], the archive or the file otherwise.
    pub destination_path: PathBuf,
    pub layout: ExportLayout,
    pub existing_files: ExportExistingFilePolicy,
    /// Every object in one file is written together, so there a failure always stops the export
    /// and leaves no file.
    pub error_policy: ExportErrorPolicy,
    pub batch_size: usize,
    pub max_rows: usize,
}

impl ExportBatchRequest {
    pub fn new(
        sources: Vec<ExportSource>,
        format: Arc<dyn DataFormat>,
        destination_path: impl Into<PathBuf>,
    ) -> Self {
        let options = format.create_options();
        Self {
            sources,
            format,
            options,
            destination_path: destination_path.into(),
            layout: ExportLayout::FilePerObjectInFolder,
            existing_files: ExportExistingFilePolicy::Overwrite,
            error_policy: ExportErrorPolicy::Stop,
            batch_size: 1_000,
            max_rows: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportBatchResult {
    pub items: Vec<ExportItemResult>,
    pub destination_path: PathBuf,
    pub elapsed: Duration,
}

impl ExportBatchResult {
    pub fn exported_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.outcome == ExportItemOutcome::Exported)
            .count()
    }
    pub fn skipped_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.outcome == ExportItemOutcome::Skipped)
            .count()
    }
    pub fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| {
                matches!(
                    i.outcome,
                    ExportItemOutcome::Failed | ExportItemOutcome::NotRun
                )
            })
            .count()
    }
    pub fn row_count(&self) -> u64 {
        self.items.iter().map(|i| i.row_count).sum()
    }
}

/// Everything a script of object definitions needs.
#[derive(Debug, Clone)]
pub struct ExportScriptRequest {
    /// The tables, views and routines to script.
    pub objects: Vec<MetadataNode>,
    pub destination_path: PathBuf,
    pub include_drop: bool,
    pub include_indexes: bool,
    pub include_foreign_keys: bool,
    /// The tables' rows follow their definitions, as INSERT statements.
    pub include_data: bool,
    pub max_rows: usize,
    pub batch_size: usize,
}

impl ExportScriptRequest {
    pub fn new(objects: Vec<MetadataNode>, destination_path: impl Into<PathBuf>) -> Self {
        Self {
            objects,
            destination_path: destination_path.into(),
            include_drop: false,
            include_indexes: true,
            include_foreign_keys: true,
            include_data: false,
            max_rows: 0,
            batch_size: 1_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScriptedObjectResult {
    pub node: MetadataNode,
    pub outcome: ExportItemOutcome,
    pub row_count: u64,
    /// Why the object, its DROP or its rows are not in the script: coded and localized.
    pub error: Option<GgsError>,
}

#[derive(Debug, Clone)]
pub struct ExportScriptResult {
    pub items: Vec<ScriptedObjectResult>,
    pub destination_path: PathBuf,
    pub elapsed: Duration,
}

impl ExportScriptResult {
    pub fn scripted_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.outcome == ExportItemOutcome::Exported)
            .count()
    }
    pub fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.outcome != ExportItemOutcome::Exported)
            .count()
    }
    pub fn row_count(&self) -> u64 {
        self.items.iter().map(|i| i.row_count).sum()
    }
}

/// Everything an import needs.
#[derive(Clone)]
pub struct ImportRequest {
    pub source_path: PathBuf,
    pub format: Arc<dyn DataFormat>,
    pub options: FormatOptions,
    /// The quoted, qualified name of the table the rows go into.
    pub target_qualified_name: String,
    /// The column mapping; empty means match by name.
    pub mappings: Vec<ColumnMapping>,
    pub create_target_if_missing: bool,
    /// The columns to declare when the target is created; empty infers them from the file.
    pub target_columns: Vec<InferredColumn>,
    /// How many rows are sampled when inferring the column types.
    pub type_sample_size: usize,
    pub error_policy: ImportErrorPolicy,
    pub conflict_policy: ImportConflictPolicy,
    /// Rows read per batch; progress is reported after each.
    pub batch_size: usize,
    /// Target columns that identify a row: when set, a row whose key exists is updated instead
    /// of inserted.
    pub upsert_keys: Vec<String>,
    /// Where the rows skipped under [`ImportErrorPolicy::SkipRow`] are written (CSV: the row
    /// number, the reason and the row's values), so they can be fixed and imported again.
    pub rejected_rows_file: Option<PathBuf>,
    /// The user chose [`Self::rejected_rows_file`] in a save dialog and confirmed replacing it;
    /// without this an existing file at that path refuses the import instead of being
    /// overwritten.
    pub overwrite_rejected_rows_file: bool,
    /// The CREATE TABLE to run when the target is created, as the user edited it; `None` writes
    /// it from the inferred columns.
    pub create_statement: Option<String>,
    /// Statements run before the import (outside its transaction), the engine's way of
    /// switching indexes, triggers or constraint checks off.
    pub before_statements: Vec<String>,
    /// Statements run after the import, whatever its outcome: switching them back on.
    pub after_statements: Vec<String>,
}

impl ImportRequest {
    pub fn new(
        source_path: impl Into<PathBuf>,
        format: Arc<dyn DataFormat>,
        target_qualified_name: impl Into<String>,
    ) -> Self {
        let options = format.create_options();
        Self {
            source_path: source_path.into(),
            format,
            options,
            target_qualified_name: target_qualified_name.into(),
            mappings: Vec::new(),
            create_target_if_missing: false,
            target_columns: Vec::new(),
            type_sample_size: 200,
            error_policy: ImportErrorPolicy::Abort,
            conflict_policy: ImportConflictPolicy::Insert,
            upsert_keys: Vec::new(),
            batch_size: 500,
            rejected_rows_file: None,
            overwrite_rejected_rows_file: false,
            create_statement: None,
            before_statements: Vec::new(),
            after_statements: Vec::new(),
        }
    }
}

// ---- the facade ----------------------------------------------------------------------------------

/// The transfer service: export, export of several objects, scripts, preview and import.
pub struct TransferService {
    registry: Arc<FormatRegistry>,
}

impl Default for TransferService {
    fn default() -> Self {
        Self::new(Arc::new(FormatRegistry::with_defaults()))
    }
}

const ROW_SAVEPOINT: &str = "ggs_import_row";

impl TransferService {
    pub fn new(registry: Arc<FormatRegistry>) -> Self {
        Self { registry }
    }

    pub fn registry(&self) -> &Arc<FormatRegistry> {
        &self.registry
    }

    /// Writes the rows of one source into a file.
    pub fn export(
        &self,
        endpoint: &dyn TransferEndpoint,
        request: &ExportRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
    ) -> GgsResult<ExportResult> {
        let started = Instant::now();
        let mut conn = endpoint.open_connection(cancel)?;
        let rows = export_to_file(
            conn.as_mut(),
            &request.source,
            request.format.as_ref(),
            &request.options,
            &transfer_context_for(endpoint, &request.source),
            &request.destination_path,
            request.batch_size,
            request.max_rows,
            &mut |rows| {
                report(
                    context,
                    None,
                    "Transfer_ExportedRows",
                    vec![rows.to_string()],
                )
            },
            cancel,
        )?;
        report(
            context,
            Some(1.0),
            "Transfer_ExportedRows",
            vec![rows.to_string()],
        );
        Ok(ExportResult {
            row_count: rows,
            destination_path: request.destination_path.clone(),
            elapsed: started.elapsed(),
        })
    }

    /// Writes the rows of several objects into a folder, an archive or one file.
    pub fn export_many(
        &self,
        endpoint: &dyn TransferEndpoint,
        request: &ExportBatchRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
    ) -> GgsResult<ExportBatchResult> {
        if request.sources.is_empty() {
            return Err(TransferError::NoExportObjects.into());
        }
        if request.layout == ExportLayout::SingleFile && !request.format.can_write_several_tables()
        {
            return Err(TransferError::OneTablePerFile(request.format.display_name_key()).into());
        }
        let started = Instant::now();
        let mut conn = endpoint.open_connection(cancel)?;
        let items = match request.layout {
            ExportLayout::FilePerObjectInFolder => {
                export_to_folder(endpoint, conn.as_mut(), request, context, cancel)?
            }
            ExportLayout::FilePerObjectInZip => {
                export_to_archive(endpoint, conn.as_mut(), request, context, cancel)?
            }
            ExportLayout::SingleFile => {
                export_to_single_file(endpoint, conn.as_mut(), request, context, cancel)?
            }
        };
        let exported = items
            .iter()
            .filter(|i| i.outcome == ExportItemOutcome::Exported)
            .count();
        report(
            context,
            Some(1.0),
            "Transfer_ExportedObjects",
            vec![exported.to_string(), items.len().to_string()],
        );
        Ok(ExportBatchResult {
            items,
            destination_path: request.destination_path.clone(),
            elapsed: started.elapsed(),
        })
    }

    /// Writes the definitions of tables, views and routines into one SQL script, in the dialect
    /// of the connection they come from, and optionally the tables' rows with them.
    pub fn export_script(
        &self,
        endpoint: &dyn TransferEndpoint,
        request: &ExportScriptRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
    ) -> GgsResult<ExportScriptResult> {
        if request.objects.is_empty() {
            return Err(TransferError::NoScriptObjects.into());
        }
        let started = Instant::now();
        let mut conn = endpoint.open_connection(cancel)?;
        let mut plan = plan_script(endpoint, conn.as_mut(), request, context, cancel)?;

        // Written beside the destination and named only once whole, as every export is: a script
        // cut short by a failure would run as if it were complete.
        let temporary = partial_path_for(&request.destination_path);
        let written = (|| -> GgsResult<()> {
            let file = File::create_new(&temporary)?;
            write_script(
                file,
                endpoint,
                conn.as_mut(),
                request,
                &mut plan,
                context,
                cancel,
            )?;
            std::fs::rename(&temporary, &request.destination_path)?;
            Ok(())
        })();
        if let Err(e) = written {
            try_delete(&temporary);
            return Err(e);
        }

        let total = request.objects.len();
        report(
            context,
            Some(1.0),
            "Transfer_ScriptedObjects",
            vec![(total - plan.failures.len()).to_string(), total.to_string()],
        );
        let items = request
            .objects
            .iter()
            .enumerate()
            .map(|(i, node)| match plan.failure_of(i) {
                Some(reason) => ScriptedObjectResult {
                    node: node.clone(),
                    outcome: ExportItemOutcome::Failed,
                    row_count: 0,
                    error: Some(reason.clone()),
                },
                None => ScriptedObjectResult {
                    node: node.clone(),
                    outcome: ExportItemOutcome::Exported,
                    row_count: plan.rows.get(&i).copied().unwrap_or(0),
                    error: None,
                },
            })
            .collect();
        Ok(ExportScriptResult {
            items,
            destination_path: request.destination_path.clone(),
            elapsed: started.elapsed(),
        })
    }

    /// Reads the columns of an existing table, for the wizard's mapping page; `None` when the
    /// table does not exist.
    pub fn read_target_schema(
        &self,
        endpoint: &dyn TransferEndpoint,
        qualified_name: &str,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<DataSchema>> {
        let mut conn = endpoint.open_connection(cancel)?;
        // A query that matches nothing is the portable way to ask any engine for a table's shape:
        // the catalogue views that would answer the same question differ per engine.
        // The target's own names, exactly: renaming one that only differs by case — "ID" next
        // to "id" on PostgreSQL — made the import write to a column that does not exist.
        let Some((columns, _)) = table_probe(query(
            conn.as_mut(),
            &format!("SELECT * FROM {qualified_name} WHERE 1 = 0"),
            0,
            cancel,
        ))?
        else {
            return Ok(None);
        };
        // Columns no import may write are not offered as targets.
        let dialect = endpoint.dialect();
        let engine = gogosql_data::admin::Engine::of(&dialect.provider_id());
        let target = target_columns(
            conn.as_mut(),
            engine,
            dialect.as_ref(),
            qualified_name,
            cancel,
        )?;
        let (keep, _) = target.split(engine, columns.iter().map(|c| c.name.as_str()));
        let columns: Vec<DriverColumn> = columns
            .into_iter()
            .zip(keep)
            .filter_map(|(c, keep)| keep.then_some(c))
            .collect();
        Ok(Some(schema_of(&columns, false)))
    }

    /// Reads the shape and the first rows of a file, for the wizard's preview.
    pub fn preview(
        &self,
        path: &Path,
        format: &dyn DataFormat,
        options: &FormatOptions,
        row_count: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<(DataSchema, Vec<DataRow>)> {
        let context = TransferContext {
            row_limit: Some(row_count.max(1)),
            ..TransferContext::none()
        };
        let mut source = open_source(path, format, options, &context)?;
        let schema = source.read_schema(cancel)?;
        let mut rows = Vec::new();
        for batch in Batches::of(source.as_mut(), row_count.max(1), cancel) {
            for row in batch? {
                rows.push(row);
                if rows.len() >= row_count {
                    return Ok((schema, rows));
                }
            }
        }
        Ok((schema, rows))
    }

    /// The CREATE TABLE an import of `request` would run if its target is missing.
    pub fn preview_create_statement(
        &self,
        dialect: Arc<dyn Dialect>,
        request: &ImportRequest,
        cancel: &CancellationToken,
    ) -> GgsResult<String> {
        let context = TransferContext::with_dialect(dialect.clone());
        let mut source = open_source(
            &request.source_path,
            request.format.as_ref(),
            &request.options,
            &context,
        )?;
        let schema = source.read_schema(cancel)?;
        let mappings = resolve_mappings(request, &schema);
        let columns = if request.target_columns.is_empty() {
            infer_columns(request, &schema, source.as_mut(), cancel)?.0
        } else {
            request.target_columns.clone()
        };
        Ok(create_table_statement(
            dialect.as_ref(),
            &request.target_qualified_name,
            &mappings,
            &columns,
        ))
    }

    /// Writes rows from a file into a database table.
    ///
    /// The rows go in inside one transaction, and so does the delete that clears the table for
    /// "replace all": emptying the table and then failing on row forty would otherwise leave the
    /// user with neither their old data nor the new. Skipping a bad row inside a transaction needs
    /// a savepoint, because several engines abandon the whole transaction on the first error; an
    /// engine without savepoints keeps the one-row-at-a-time behaviour for that one policy rather
    /// than failing every row after the first.
    pub fn import(
        &self,
        endpoint: &dyn TransferEndpoint,
        request: &ImportRequest,
        context: &dyn TaskContext,
        cancel: &CancellationToken,
    ) -> GgsResult<ImportResult> {
        if endpoint.descriptor().is_read_only {
            // An import writes, and a connection tagged read-only promised it would not.
            return Err(read_only_refusal("An import"));
        }
        let started = Instant::now();
        let dialect = endpoint.dialect();
        let mut conn = endpoint.open_connection(cancel)?;
        let transfer_context = TransferContext::with_dialect(dialect.clone());
        let mut source = open_source(
            &request.source_path,
            request.format.as_ref(),
            &request.options,
            &transfer_context,
        )?;
        let schema = source.read_schema(cancel)?;
        let mappings = resolve_mappings(request, &schema);
        if mappings.is_empty() {
            return Err(TransferError::NoMappedColumn.into());
        }

        let target = &request.target_qualified_name;
        // Everything that can be refused in advance is checked before the table is created and
        // before any "before" statement runs: those may change the database for good (triggers
        // or constraints switched off), and once one has run the "after" statements must run
        // whatever happens.
        let skip_rows = request.error_policy == ImportErrorPolicy::SkipRow;
        let has_savepoints = conn.supports_savepoints();
        let use_transaction = !skip_rows || has_savepoints;
        let skip_with_savepoints = skip_rows && has_savepoints;
        if request.conflict_policy == ImportConflictPolicy::ReplaceAll && !use_transaction {
            // Without savepoints a skipped row cannot be undone inside a transaction, so there
            // would be none, and the DELETE would stand even if the import then failed.
            return Err(TransferError::ReplaceNeedsSavepoints.into());
        }
        // Columns the engine computes itself never take a value; an identity it always
        // generates takes one only with the engine's override clause: the rule scripts and
        // copies follow, applied to an existing target.
        let engine = gogosql_data::admin::Engine::of(&dialect.provider_id());
        let (mappings, overriding) = insertable_mappings(
            conn.as_mut(),
            engine,
            dialect.as_ref(),
            target,
            mappings,
            &request.upsert_keys,
            cancel,
        )?;
        if mappings.is_empty() {
            return Err(TransferError::NoMappedColumn.into());
        }
        let insert_sql = if request.upsert_keys.is_empty() {
            insert_statement(dialect.as_ref(), target, &mappings, overriding)
        } else {
            let columns: Vec<String> = mappings.iter().map(|m| m.target_column.clone()).collect();
            let values: Vec<String> = (0..mappings.len())
                .map(|index| dialect.parameter_reference(&format!("p{index}")))
                .collect();
            gogosql_data::admin::Upsert {
                table: target,
                columns: &columns,
                keys: &request.upsert_keys,
                values: &values,
                overriding,
            }
            .statement(engine, dialect.as_ref())
            .ok_or_else(|| GgsError::from(TransferError::NoUpsert))?
        };

        // The rejected-rows file's refusals come before anything changes the database; the file
        // itself is opened below, once the rows are about to be read.
        if skip_rows && let Some(path) = &request.rejected_rows_file {
            RejectedRowsFile::check(
                path,
                &request.source_path,
                request.overwrite_rejected_rows_file,
            )?;
        }
        let created =
            request.create_target_if_missing && !target_exists(conn.as_mut(), target, cancel)?;
        if created {
            let columns = if request.target_columns.is_empty() {
                let (columns, sample) = infer_columns(request, &schema, source.as_mut(), cancel)?;
                if !sample.is_empty() {
                    source = Box::new(Replayed {
                        read: sample.into_iter(),
                        rest: source,
                    });
                }
                columns
            } else {
                request.target_columns.clone()
            };
            match request
                .create_statement
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(statement) => {
                    execute(conn.as_mut(), statement.trim_end_matches(';'), &[], cancel)
                        .map(|_| ())?
                }
                None => create_target(
                    conn.as_mut(),
                    dialect.as_ref(),
                    target,
                    &mappings,
                    &columns,
                    cancel,
                )?,
            }
        }
        let mut inserted = 0u64;
        let mut row_number = 0u64;
        let mut rejected = Vec::new();
        let mut rejected_count = 0u64;
        // Opened before the first row and written as rows are skipped: nothing of a million
        // failing rows waits in memory.
        let mut rejected_file = None;
        let mut rejected_file_error = None;
        let mut began = false;
        // From here on every exit goes through `outcome`, so the "after" statements always run.
        let outcome = (|| -> GgsResult<()> {
            for statement in &request.before_statements {
                execute(conn.as_mut(), statement, &[], cancel)?;
            }
            if skip_rows && let Some(path) = &request.rejected_rows_file {
                rejected_file = Some(RejectedRowsFile::create(
                    path,
                    &request.source_path,
                    request.overwrite_rejected_rows_file,
                    &mappings,
                )?);
            }
            // Read once the table is certainly there, created or not, and before the transaction:
            // the types decide how each text value from the file is bound.
            let target_types = read_column_types(conn.as_mut(), target, &mappings, cancel)?;
            if use_transaction {
                conn.begin()?;
                began = true;
            }
            if request.conflict_policy == ImportConflictPolicy::ReplaceAll {
                execute(conn.as_mut(), &format!("DELETE FROM {target}"), &[], cancel)?;
            }
            for batch in Batches::of(source.as_mut(), request.batch_size.max(1), cancel) {
                for row in batch? {
                    cancel.check()?;
                    row_number += 1;
                    if skip_with_savepoints {
                        conn.savepoint(ROW_SAVEPOINT)?;
                    }
                    let kept = rejected_file
                        .is_some()
                        .then(|| mapped_values(&mappings, &row));
                    match insert_row(
                        conn.as_mut(),
                        dialect.as_ref(),
                        &insert_sql,
                        &mappings,
                        &target_types,
                        row,
                        cancel,
                    ) {
                        Ok(()) => {
                            inserted += 1;
                            if skip_with_savepoints {
                                conn.release_savepoint(ROW_SAVEPOINT)?;
                            }
                        }
                        Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
                        // A driver refuses some values before the engine sees them, and that is a
                        // bad row too, not a reason to roll back the whole import under "skip rows
                        // that fail". The row is recorded rather than silently dropped: an import
                        // that reports "done" while having discarded rows is worse than one that
                        // fails outright.
                        // Only errors about the row itself are skipped; a lost connection or an
                        // aborted transaction fails the import.
                        Err(e) if skip_rows && is_row_error(&e) => {
                            if skip_with_savepoints {
                                conn.rollback_to_savepoint(ROW_SAVEPOINT)?;
                                conn.release_savepoint(ROW_SAVEPOINT)?;
                            }
                            let reason = e.to_string();
                            if let (Some(file), Some(values)) = (rejected_file.as_mut(), kept) {
                                file.write(row_number, &reason, &values)?;
                            }
                            rejected_count += 1;
                            if rejected.len() < ImportResult::REJECTED_KEPT {
                                rejected.push(RejectedRow { row_number, reason });
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                report(
                    context,
                    None,
                    "Transfer_ImportedRows",
                    vec![inserted.to_string()],
                );
            }
            if use_transaction {
                conn.commit()?;
            }
            Ok(())
        })();

        if outcome.is_err() && began {
            // A rollback fails when the connection is already gone or the commit itself was
            // what failed. The engine then discards the transaction on its own, and the error
            // worth reporting is the one that caused all this.
            let _ = conn.rollback();
        }
        if outcome.is_err() && created {
            // The table this import created holds nothing the user had before: a failed or
            // cancelled import leaves the database as it found it.
            if let Err(e) = execute(
                conn.as_mut(),
                &format!("DROP TABLE {target}"),
                &[],
                &CancellationToken::none(),
            ) {
                tracing::warn!(target: "gogosql_transfer", "Dropping the new table failed: {e}");
            }
        }
        for statement in &request.after_statements {
            // Switched back on whatever happened; a failure here must not hide the import's own.
            if let Err(e) = execute(conn.as_mut(), statement, &[], &CancellationToken::none()) {
                tracing::warn!(target: "gogosql_transfer", "After-import statement failed: {e}");
            }
        }
        if let Some(file) = rejected_file.take()
            && let Err(e) = file.finish(rejected_count)
        {
            rejected_file_error = Some(e);
        }
        // The import's own error comes first; the file's only when the import itself went well.
        outcome?;
        if let Some(e) = rejected_file_error {
            return Err(e);
        }

        report(
            context,
            Some(1.0),
            "Transfer_ImportedRows",
            vec![inserted.to_string()],
        );
        Ok(ImportResult {
            inserted_rows: inserted,
            rejected_count,
            rejected,
            elapsed: started.elapsed(),
        })
    }

    /// Exports rows already in memory — a grid's result — to a file.
    pub fn export_result_set(
        &self,
        result: &gogosql_abstractions::ResultSet,
        format: &dyn DataFormat,
        options: &FormatOptions,
        path: &Path,
        context: &TransferContext,
        cancel: &CancellationToken,
    ) -> GgsResult<ExportResult> {
        export_result_set(result, format, options, path, context, cancel)
    }
}

/// Exports rows already in memory — a grid's result — to a file, through the same partial-file
/// discipline as every export. The columns keep the names the grid shows, made unique.
pub fn export_result_set(
    result: &gogosql_abstractions::ResultSet,
    format: &dyn DataFormat,
    options: &FormatOptions,
    path: &Path,
    context: &TransferContext,
    cancel: &CancellationToken,
) -> GgsResult<ExportResult> {
    let started = Instant::now();
    let columns: Vec<DriverColumn> = result
        .columns
        .iter()
        .map(|c| DriverColumn::new(c.name.clone(), c.engine_type_name.clone(), c.kind))
        .collect();
    let schema = schema_of(&columns, true);
    let rows = write_file(path, |output| {
        let mut sink = format.create_sink(output, options, context)?;
        sink.start(&schema, cancel)?;
        let count = copy_rows(
            &result.rows.rows,
            schema.columns.len(),
            &mut |b| sink.write(b, cancel),
            1_000,
            0,
            &mut |_| {},
            cancel,
        )?;
        sink.complete(cancel)?;
        Ok(count)
    })?;
    Ok(ExportResult {
        row_count: rows,
        destination_path: path.to_path_buf(),
        elapsed: started.elapsed(),
    })
}

// ---- helpers -------------------------------------------------------------------------------------

/// The refusal of a transfer that would write through a connection tagged read-only: one coded,
/// localized error for the import and the database copy alike. `what` names the operation in the
/// technical message.
pub(crate) fn read_only_refusal(what: &str) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Error_ReadOnlyConnection")
            .code("GGS-RO-0002")
            .remediation("Remediation_UseWritableConnection")
            .technical(format!(
                "{what} was requested on a connection tagged read-only."
            )),
    )
}

fn report(context: &dyn TaskContext, fraction: Option<f64>, key: &str, args: Vec<String>) {
    context.report(TaskProgress {
        fraction: fraction.map(|f| f.clamp(0.0, 1.0)),
        message_key: Some(key.to_string()),
        message_arguments: args,
    });
}

fn transfer_context_for(endpoint: &dyn TransferEndpoint, source: &ExportSource) -> TransferContext {
    TransferContext {
        dialect: Some(endpoint.dialect()),
        source_name: match source {
            ExportSource::Table { display_name, .. } => Some(display_name.clone()),
            ExportSource::Query { .. } => None,
        },
        source_qualified_name: match source {
            ExportSource::Table { qualified_name, .. } => Some(qualified_name.clone()),
            ExportSource::Query { .. } => None,
        },
        row_limit: None,
    }
}

fn build_export_sql(source: &ExportSource) -> String {
    match source {
        ExportSource::Table { qualified_name, .. } => format!("SELECT * FROM {qualified_name}"),
        ExportSource::Query { sql, .. } => sql.clone(),
    }
}

/// `<path>.<id>.partial`, beside the destination.
pub(crate) fn partial_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.partial", uuid::Uuid::new_v4().simple()));
    PathBuf::from(name)
}

fn try_delete(path: &Path) {
    // The export already failed and that failure is what gets reported; a leftover partial file
    // carries its own suffix and cannot be mistaken for the result.
    let _ = std::fs::remove_file(path);
}

/// Writes a file through a partial file that takes the destination's name only once `write`
/// succeeds; on failure the partial file is removed.
fn write_file<R>(
    path: &Path,
    write: impl FnOnce(crate::format::Output) -> GgsResult<R>,
) -> GgsResult<R> {
    let temporary = partial_path_for(path);
    let result = (|| {
        let file = File::create_new(&temporary)?;
        // The sink owns the file and closes it when it is dropped, inside `write`, before the
        // rename: Windows refuses to move a file that is still open.
        let value = write(Box::new(file))?;
        std::fs::rename(&temporary, path)?;
        Ok(value)
    })();
    if result.is_err() {
        try_delete(&temporary);
    }
    result
}

/// Runs a statement and returns its first row set.
fn query(
    conn: &mut dyn DriverConnection,
    sql: &str,
    max_rows: usize,
    cancel: &CancellationToken,
) -> GgsResult<(Vec<DriverColumn>, Vec<Vec<Value>>)> {
    cancel.check()?;
    let (results, _) = conn.run(
        sql,
        &[],
        &CommandOptions {
            max_rows,
            ..CommandOptions::default()
        },
        cancel,
    )?;
    for result in results {
        if let DriverResult::Rows { columns, rows, .. } = result {
            return Ok((columns, rows));
        }
    }
    Ok((Vec::new(), Vec::new()))
}

/// Streams the first row set of a statement: `start` gets its shape once, before any row; `write`
/// gets the rows a batch at a time, each checked for cancellation, so an export never holds the
/// whole result. Returns the number of rows written.
#[allow(clippy::too_many_arguments)]
fn stream_query(
    conn: &mut dyn DriverConnection,
    sql: &str,
    max_rows: usize,
    batch_size: usize,
    unique_names: bool,
    cancel: &CancellationToken,
    start: &mut dyn FnMut(&DataSchema) -> GgsResult<()>,
    write: &mut dyn FnMut(&[DataRow]) -> GgsResult<()>,
    report_rows: &mut dyn FnMut(u64),
) -> GgsResult<u64> {
    cancel.check()?;
    let mut width: Option<usize> = None;
    let mut count = 0u64;
    let limit = if max_rows > 0 {
        max_rows as u64
    } else {
        u64::MAX
    };
    let options = CommandOptions {
        max_rows,
        ..CommandOptions::default()
    };
    conn.stream_rows(
        sql,
        &[],
        &options,
        batch_size.max(1),
        cancel,
        &mut |columns, mut rows| {
            cancel.check()?;
            let width = match width {
                Some(w) => w,
                None => {
                    let schema = schema_of(columns, unique_names);
                    start(&schema)?;
                    *width.insert(schema.columns.len())
                }
            };
            rows.truncate(usize::try_from(limit - count).unwrap_or(usize::MAX));
            if rows.is_empty() {
                return Ok(());
            }
            for row in &mut rows {
                row.resize(width, Value::Null);
            }
            write(&rows)?;
            count += rows.len() as u64;
            report_rows(count);
            Ok(())
        },
    )?;
    if width.is_none() {
        start(&schema_of(&[], unique_names))?;
    }
    Ok(count)
}

fn execute(
    conn: &mut dyn DriverConnection,
    sql: &str,
    params: &[(String, Value)],
    cancel: &CancellationToken,
) -> GgsResult<()> {
    cancel.check()?;
    conn.run(sql, params, &CommandOptions::default(), cancel)
        .map(|_| ())
}

/// The shape of a result. A join easily returns two columns called id, and an expression may have
/// no name at all; every format that keys a row by name kept only one of the duplicates, so with
/// `unique_names` each column is given a name of its own here, once, for all.
pub(crate) fn schema_of(columns: &[DriverColumn], unique_names: bool) -> DataSchema {
    let names: Vec<String> = if unique_names {
        crate::formats::unique_names(columns.iter().map(|c| c.name.clone()))
    } else {
        columns
            .iter()
            .enumerate()
            .map(|(ordinal, column)| {
                if column.name.trim().is_empty() {
                    format!("column{}", ordinal + 1)
                } else {
                    column.name.clone()
                }
            })
            .collect()
    };
    DataSchema {
        columns: columns
            .iter()
            .zip(names)
            .map(|(column, name)| DataColumn {
                name,
                kind: column.kind,
                is_nullable: true,
            })
            .collect(),
    }
}

/// A row handed to [`copy_rows`]: owned rows are moved into the batch, borrowed ones copied.
trait IntoRow {
    fn into_row(self, width: usize) -> DataRow;
}

impl IntoRow for Vec<Value> {
    fn into_row(mut self, width: usize) -> DataRow {
        self.resize(width, Value::Null);
        self
    }
}

impl IntoRow for &Vec<Value> {
    fn into_row(self, width: usize) -> DataRow {
        (0..width)
            .map(|i| self.get(i).cloned().unwrap_or(Value::Null))
            .collect()
    }
}

/// Moves rows to a writer a batch at a time; returns the number moved.
fn copy_rows<R: IntoRow>(
    rows: impl IntoIterator<Item = R>,
    width: usize,
    write: &mut dyn FnMut(&[DataRow]) -> GgsResult<()>,
    batch_size: usize,
    max_rows: usize,
    report_rows: &mut dyn FnMut(u64),
    cancel: &CancellationToken,
) -> GgsResult<u64> {
    let size = batch_size.max(1);
    let limit = if max_rows > 0 { max_rows } else { usize::MAX };
    let mut count = 0u64;
    let mut rows = rows.into_iter().take(limit).peekable();
    while rows.peek().is_some() {
        cancel.check()?;
        let batch: Vec<DataRow> = rows
            .by_ref()
            .take(size)
            .map(|r| r.into_row(width))
            .collect();
        write(&batch)?;
        count += batch.len() as u64;
        if batch.len() == size {
            report_rows(count);
        }
    }
    Ok(count)
}

/// Writes the rows of one source to a file, which takes its name only once it is whole.
#[allow(clippy::too_many_arguments)]
fn export_to_file(
    conn: &mut dyn DriverConnection,
    source: &ExportSource,
    format: &dyn DataFormat,
    options: &FormatOptions,
    context: &TransferContext,
    destination: &Path,
    batch_size: usize,
    max_rows: usize,
    report_rows: &mut dyn FnMut(u64),
    cancel: &CancellationToken,
) -> GgsResult<u64> {
    write_file(destination, |output| {
        export_rows(
            conn,
            source,
            format,
            options,
            context,
            output,
            batch_size,
            max_rows,
            report_rows,
            cancel,
        )
    })
}

/// Streams the rows of one source through a format's sink into `output`; the sink, and with it
/// `output`, is closed before this returns. Returns the number of rows written.
#[allow(clippy::too_many_arguments)]
fn export_rows(
    conn: &mut dyn DriverConnection,
    source: &ExportSource,
    format: &dyn DataFormat,
    options: &FormatOptions,
    context: &TransferContext,
    output: crate::format::Output,
    batch_size: usize,
    max_rows: usize,
    report_rows: &mut dyn FnMut(u64),
    cancel: &CancellationToken,
) -> GgsResult<u64> {
    let mut sink = format.create_sink(output, options, context)?;
    let sink = std::cell::RefCell::new(&mut sink);
    let count = stream_query(
        conn,
        &build_export_sql(source),
        max_rows,
        batch_size,
        true,
        cancel,
        &mut |schema| sink.borrow_mut().start(schema, cancel),
        &mut |b| sink.borrow_mut().write(b, cancel),
        report_rows,
    )?;
    sink.into_inner().complete(cancel)?;
    Ok(count)
}

/// Reports that an object of an export of several is under way; returns what reports its rows.
fn report_object<'a>(
    context: &'a dyn TaskContext,
    index: usize,
    count: usize,
    source: &'a ExportSource,
) -> impl FnMut(u64) + 'a {
    let fraction = index as f64 / count as f64;
    report(
        context,
        Some(fraction),
        "Transfer_ExportingObject",
        vec![
            (index + 1).to_string(),
            count.to_string(),
            source.display_name().to_string(),
        ],
    );
    move |rows| {
        report(
            context,
            Some(fraction),
            "Transfer_ExportingObjectRows",
            vec![
                (index + 1).to_string(),
                count.to_string(),
                source.display_name().to_string(),
                rows.to_string(),
            ],
        )
    }
}

/// Names a file for each object, from its name, never twice the same, through the one file-name
/// rule ([`crate::saved::safe_file_stem`]).
pub fn file_names_for(sources: &[ExportSource], format: &dyn DataFormat) -> Vec<String> {
    let extension = format.default_extension();
    let mut taken = std::collections::HashSet::new();
    sources
        .iter()
        .map(|source| {
            let mut stem = crate::saved::safe_file_stem(source.display_name(), true);
            if stem.is_empty() {
                stem = "export".into();
            }
            let mut name = format!("{stem}{extension}");
            let mut suffix = 2;
            while !taken.insert(name.to_lowercase()) {
                name = format!("{stem}_{suffix}{extension}");
                suffix += 1;
            }
            name
        })
        .collect()
}

fn item(
    source: &ExportSource,
    outcome: ExportItemOutcome,
    rows: u64,
    name: &str,
    error: Option<GgsError>,
) -> ExportItemResult {
    ExportItemResult {
        source: source.clone(),
        outcome,
        row_count: rows,
        file_name: Some(name.to_string()),
        error,
    }
}

/// Exports each object to a file of its own in a folder.
fn export_to_folder(
    endpoint: &dyn TransferEndpoint,
    conn: &mut dyn DriverConnection,
    request: &ExportBatchRequest,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
) -> GgsResult<Vec<ExportItemResult>> {
    std::fs::create_dir_all(&request.destination_path)?;
    let names = file_names_for(&request.sources, request.format.as_ref());
    let mut items = Vec::with_capacity(request.sources.len());
    let count = request.sources.len();

    for (index, source) in request.sources.iter().enumerate() {
        let path = request.destination_path.join(&names[index]);
        if request.existing_files == ExportExistingFilePolicy::Skip && path.exists() {
            items.push(item(
                source,
                ExportItemOutcome::Skipped,
                0,
                &names[index],
                None,
            ));
            continue;
        }
        let mut reporter = report_object(context, index, count, source);
        let result = export_to_file(
            conn,
            source,
            request.format.as_ref(),
            &request.options,
            &transfer_context_for(endpoint, source),
            &path,
            request.batch_size,
            request.max_rows,
            &mut reporter,
            cancel,
        );
        match result {
            Ok(rows) => items.push(item(
                source,
                ExportItemOutcome::Exported,
                rows,
                &names[index],
                None,
            )),
            Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
            Err(e) => {
                // The files already written are whole and stay: each took its name only once it
                // was complete, and a later failure changes nothing about them.
                items.push(item(
                    source,
                    ExportItemOutcome::Failed,
                    0,
                    &names[index],
                    Some(e),
                ));
                if request.error_policy == ExportErrorPolicy::Stop {
                    for (later, source) in request.sources.iter().enumerate().skip(index + 1) {
                        items.push(item(
                            source,
                            ExportItemOutcome::NotRun,
                            0,
                            &names[later],
                            None,
                        ));
                    }
                    break;
                }
            }
        }
    }
    Ok(items)
}

/// The archive being written, shared between the export and the sink writing its current entry.
type SharedArchive = Arc<std::sync::Mutex<zip::ZipWriter<BufWriter<File>>>>;

/// The entry of an archive being written, as the output a format's sink writes into.
/// **Adapter** (GoF): a sink takes an owned writer; this one forwards to the archive's open entry
/// and gives the archive back once the sink is dropped.
struct ArchiveEntry(SharedArchive);

impl ArchiveEntry {
    fn archive(
        &self,
    ) -> std::io::Result<std::sync::MutexGuard<'_, zip::ZipWriter<BufWriter<File>>>> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("the archive being written was abandoned"))
    }
}

impl Write for ArchiveEntry {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.archive()?.write(buf)
    }
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.archive()?.write_all(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.archive()?.flush()
    }
}

/// Exports each object to a file of its own inside a ZIP archive.
///
/// Each object streams straight into its entry, nothing staged on disk or in memory. An entry
/// that fails half-way is taken back out of the archive ([`zip::ZipWriter::abort_file`] rewinds
/// to where it began, and the file is cut at the end of the archive once finished), so a
/// failed object leaves nothing cut short behind. The archive itself is built beside the
/// destination and takes its name only once it is finished. An object that fails with the Stop
/// policy abandons the whole archive, since an archive is one result.
fn export_to_archive(
    endpoint: &dyn TransferEndpoint,
    conn: &mut dyn DriverConnection,
    request: &ExportBatchRequest,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
) -> GgsResult<Vec<ExportItemResult>> {
    use zip::write::SimpleFileOptions;

    let names = file_names_for(&request.sources, request.format.as_ref());
    let temporary_archive = partial_path_for(&request.destination_path);
    let count = request.sources.len();
    let mut items = Vec::with_capacity(count);

    let result = (|| -> GgsResult<()> {
        let file = File::create_new(&temporary_archive)?;
        let archive: SharedArchive = Arc::new(std::sync::Mutex::new(zip::ZipWriter::new(
            BufWriter::with_capacity(1 << 16, file),
        )));
        let entry_options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(true);
        for (index, source) in request.sources.iter().enumerate() {
            archive
                .lock()
                .map_err(io_error)?
                .start_file(names[index].as_str(), entry_options)
                .map_err(io_error)?;
            let mut reporter = report_object(context, index, count, source);
            let exported = export_rows(
                conn,
                source,
                request.format.as_ref(),
                &request.options,
                &transfer_context_for(endpoint, source),
                Box::new(ArchiveEntry(archive.clone())),
                request.batch_size,
                request.max_rows,
                &mut reporter,
                cancel,
            );
            match exported {
                Ok(rows) => items.push(item(
                    source,
                    ExportItemOutcome::Exported,
                    rows,
                    &names[index],
                    None,
                )),
                Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
                Err(e) if request.error_policy == ExportErrorPolicy::Continue => {
                    archive
                        .lock()
                        .map_err(io_error)?
                        .abort_file()
                        .map_err(io_error)?;
                    items.push(item(
                        source,
                        ExportItemOutcome::Failed,
                        0,
                        &names[index],
                        Some(e),
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        let archive = Arc::try_unwrap(archive)
            .map_err(|_| io_error("the archive is still being written"))?
            .into_inner()
            .map_err(io_error)?;
        let finished = archive.finish().map_err(io_error)?;
        let mut file = finished.into_inner().map_err(|e| io_error(e.error()))?;
        // An entry taken back out was rewound over, not erased: whatever it wrote past the end
        // of the finished archive would hide the archive's directory from its readers.
        let end = std::io::Seek::stream_position(&mut file)?;
        file.set_len(end)?;
        drop(file);
        if items
            .iter()
            .any(|i| i.outcome == ExportItemOutcome::Exported)
        {
            std::fs::rename(&temporary_archive, &request.destination_path)?;
        } else {
            // Nothing went into it: an empty archive would replace an earlier one for nothing.
            try_delete(&temporary_archive);
        }
        Ok(())
    })();

    if let Err(e) = result {
        try_delete(&temporary_archive);
        return Err(e);
    }
    Ok(items)
}

/// Exports every object into one file of a format that holds several tables. The tables are
/// written together, so any failure abandons the file: a workbook missing one sheet, or a script
/// cut short, would pass for a complete export.
fn export_to_single_file(
    endpoint: &dyn TransferEndpoint,
    conn: &mut dyn DriverConnection,
    request: &ExportBatchRequest,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
) -> GgsResult<Vec<ExportItemResult>> {
    let file_name = request
        .destination_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let count = request.sources.len();
    let transfer_context = TransferContext::with_dialect(endpoint.dialect());
    write_file(&request.destination_path, |output| {
        let mut sink: Box<dyn MultiTableDataSink> =
            request
                .format
                .create_multi_table_sink(output, &request.options, &transfer_context)?;
        let mut items = Vec::with_capacity(count);
        for (index, source) in request.sources.iter().enumerate() {
            let mut reporter = report_object(context, index, count, source);
            let table = std::cell::RefCell::new(&mut sink);
            let written = stream_query(
                conn,
                &build_export_sql(source),
                request.max_rows,
                request.batch_size,
                true,
                cancel,
                &mut |schema| {
                    table
                        .borrow_mut()
                        .begin_table(TableName::of(source), schema, cancel)
                },
                &mut |b| table.borrow_mut().write(b, cancel),
                &mut reporter,
            )?;
            sink.end_table(cancel)?;
            items.push(item(
                source,
                ExportItemOutcome::Exported,
                written,
                &file_name,
                None,
            ));
        }
        sink.complete(cancel)?;
        Ok(items)
    })
}

/// Opens a file for a format to read.
fn open_source(
    path: &Path,
    format: &dyn DataFormat,
    options: &FormatOptions,
    context: &TransferContext,
) -> GgsResult<Box<dyn DataSource>> {
    let file = File::open(path)?;
    format.open_source(Box::new(std::io::BufReader::new(file)), options, context)
}

fn resolve_mappings(request: &ImportRequest, schema: &DataSchema) -> Vec<ColumnMapping> {
    if !request.mappings.is_empty() {
        return request.mappings.clone();
    }
    // With no explicit mapping the file's own column names are used, which is what a file
    // exported from the same table will always match.
    schema
        .columns
        .iter()
        .enumerate()
        .map(|(index, c)| ColumnMapping {
            source_column: c.name.clone(),
            target_column: c.name.clone(),
            source_index: index,
        })
        .collect()
}

/// Asks the engine whether a table exists, the portable way.
fn target_exists(
    conn: &mut dyn DriverConnection,
    qualified_name: &str,
    cancel: &CancellationToken,
) -> GgsResult<bool> {
    Ok(table_probe(execute(
        conn,
        &format!("SELECT * FROM {qualified_name} WHERE 1 = 0"),
        &[],
        cancel,
    ))?
    .is_some())
}

/// The one rule for reading the answer of a `SELECT * FROM t WHERE 1 = 0` probe: an error about
/// the statement's target means the table is not there (`None`), an ordinary answer the import
/// uses to decide whether to create it; a cancel or a lost connection is a failure, never a
/// missing table, so the import does not propose creating a table that exists.
pub(crate) fn table_probe<T>(result: GgsResult<T>) -> GgsResult<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if !is_row_error(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

/// Whether an error is about one statement's data or target (a bad value, a constraint, a missing
/// table) rather than the connection or the transaction, which no later statement survives.
fn is_row_error(error: &GgsError) -> bool {
    if error.is_connection_lost() {
        return false;
    }
    match error {
        GgsError::Cancelled | GgsError::Io { .. } => false,
        GgsError::Database {
            sql_state: Some(state),
            ..
        } => {
            let class = state.get(..2).unwrap_or("");
            // 25 invalid transaction state, 40 rollback, 53 resources, 57 operator intervention
            // (shutdown), 58 system error, HY/IM driver-manager failures. Class 08 (connection)
            // is the providers' structured connection-lost kind, handled above.
            !matches!(class, "25" | "40" | "53" | "57" | "58" | "IM")
                && !matches!(state.as_str(), "HYT00" | "HYT01" | "HY000")
        }
        GgsError::Database { .. } | GgsError::Detailed(_) | GgsError::Other(_) => true,
    }
}

/// Reads a sample of the file and works out what each column holds. The sample comes from the
/// import's own source, and the rows read are handed back for the import to replay first, so the
/// file is parsed once.
fn infer_columns(
    request: &ImportRequest,
    schema: &DataSchema,
    source: &mut dyn DataSource,
    cancel: &CancellationToken,
) -> GgsResult<(Vec<InferredColumn>, Vec<DataRow>)> {
    if request.type_sample_size == 0 {
        let columns = schema
            .columns
            .iter()
            .enumerate()
            .map(|(index, c)| InferredColumn {
                name: c.name.clone(),
                kind: InferredColumnType::Text,
                is_nullable: true,
                type_name: None,
                source_index: Some(index),
            })
            .collect();
        return Ok((columns, Vec::new()));
    }
    let mut rows = Vec::new();
    for batch in Batches::of(source, request.type_sample_size, cancel) {
        rows.extend(batch?);
        if rows.len() >= request.type_sample_size {
            break;
        }
    }
    Ok((infer(schema, &rows), rows))
}

/// A source whose first rows were already read (a type sample): they come out again before the
/// rest. **Decorator** (GoF) over a [`DataSource`].
struct Replayed {
    read: std::vec::IntoIter<DataRow>,
    rest: Box<dyn DataSource>,
}

impl DataSource for Replayed {
    fn read_schema(&mut self, cancel: &CancellationToken) -> GgsResult<DataSchema> {
        self.rest.read_schema(cancel)
    }

    fn read_batch(
        &mut self,
        batch_size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        match crate::format::next_slice(&mut self.read, batch_size.max(1), cancel)? {
            Some(rows) => Ok(Some(rows)),
            None => self.rest.read_batch(batch_size, cancel),
        }
    }
}

/// The values of `row` that the mappings use, one per mapping and in mapping order: the rejected
/// rows file's header lists exactly these columns.
fn mapped_values(mappings: &[ColumnMapping], row: &DataRow) -> DataRow {
    mappings
        .iter()
        .map(|m| row.get(m.source_index).cloned().unwrap_or(Value::Null))
        .collect()
}

/// The rejected-rows CSV, written as rows are skipped. Created before the first row, so a path
/// that cannot be written fails the import at once; removed at the end when no row was skipped,
/// but only when the import itself created it.
struct RejectedRowsFile {
    path: PathBuf,
    writer: std::io::BufWriter<File>,
    /// The file did not exist before the import: only then may an empty one be removed.
    created: bool,
}

impl RejectedRowsFile {
    /// The refusals [`RejectedRowsFile::create`] would raise, checked before the import changes
    /// anything: the file is never the import's own source, and an existing file is refused
    /// unless `overwrite` says the user chose it and confirmed replacing it.
    fn check(path: &Path, source: &Path, overwrite: bool) -> GgsResult<()> {
        if same_file(path, source) {
            return Err(Self::is_source(path));
        }
        if !overwrite && path.try_exists().unwrap_or(false) {
            return Err(Self::exists(path));
        }
        Ok(())
    }

    fn is_source(path: &Path) -> GgsError {
        GgsError::detailed(
            ErrorDetail::new("Error_RejectedFileIsSource")
                .code("GGS-TRF-0001")
                .arg(path.display())
                .technical(format!(
                    "The rejected-rows file {} is the file being imported.",
                    path.display()
                )),
        )
    }

    fn exists(path: &Path) -> GgsError {
        GgsError::detailed(
            ErrorDetail::new("Error_RejectedFileExists")
                .code("GGS-TRF-0002")
                .arg(path.display())
                .technical(format!(
                    "The rejected-rows file {} already exists.",
                    path.display()
                )),
        )
    }

    /// Opens the file, with the same refusals as [`RejectedRowsFile::check`] (a file that
    /// appeared in between is still never overwritten without consent).
    fn create(
        path: &Path,
        source: &Path,
        overwrite: bool,
        mappings: &[ColumnMapping],
    ) -> GgsResult<Self> {
        if same_file(path, source) {
            return Err(Self::is_source(path));
        }
        let (file, created) = match File::create_new(path) {
            Ok(file) => (file, true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && overwrite => {
                (File::create(path).map_err(|e| Self::error(path, e))?, false)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(Self::exists(path));
            }
            Err(e) => return Err(Self::error(path, e)),
        };
        let mut this = Self {
            path: path.to_path_buf(),
            writer: std::io::BufWriter::new(file),
            created,
        };
        let mut header = String::from("row_number,reason");
        for m in mappings {
            header.push(',');
            header.push_str(&Self::field(&m.source_column));
        }
        header.push('\n');
        this.put(&header)?;
        Ok(this)
    }

    fn field(text: &str) -> std::borrow::Cow<'_, str> {
        if text.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", text.replace('"', "\"\"")).into()
        } else {
            text.into()
        }
    }

    fn write(&mut self, number: u64, reason: &str, values: &[Value]) -> GgsResult<()> {
        let mut line = number.to_string();
        line.push(',');
        line.push_str(&Self::field(reason));
        for v in values {
            line.push(',');
            line.push_str(&Self::field(&v.to_invariant_string().unwrap_or_default()));
        }
        line.push('\n');
        self.put(&line)
    }

    fn put(&mut self, text: &str) -> GgsResult<()> {
        self.writer
            .write_all(text.as_bytes())
            .map_err(|e| Self::error(&self.path, e))
    }

    /// Flushes the file, or removes it when no row was skipped.
    fn finish(mut self, rejected: u64) -> GgsResult<()> {
        if rejected == 0 && self.created {
            drop(self.writer);
            try_delete(&self.path);
            return Ok(());
        }
        self.writer.flush().map_err(|e| Self::error(&self.path, e))
    }

    fn error(path: &Path, e: std::io::Error) -> GgsError {
        TransferError::RejectedRowsFile {
            path: path.display().to_string(),
            detail: e.to_string(),
        }
        .into()
    }
}

/// Whether two paths name the same file: compared after resolving links and relative parts, and
/// as written when either cannot be resolved (a file not created yet).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// A rejected-rows path next to `source` that no file holds yet: `<stem>_rejected.csv`, then
/// `<stem>_rejected_2.csv` and so on. Asks the file system, so it belongs on a background thread.
pub fn fresh_rejected_rows_path(source: &Path) -> PathBuf {
    let folder = source.parent().unwrap_or_else(|| Path::new(""));
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "import".into());
    (1u32..)
        .map(|n| {
            let suffix = if n == 1 {
                String::new()
            } else {
                format!("_{n}")
            };
            folder.join(format!("{stem}_rejected{suffix}.csv"))
        })
        .find(|p| !p.exists())
        .unwrap_or_else(|| folder.join(format!("{stem}_rejected.csv")))
}

/// The CREATE TABLE an import would run for a missing target, for the user to review and edit.
pub fn create_table_statement(
    dialect: &dyn Dialect,
    qualified_name: &str,
    mappings: &[ColumnMapping],
    inferred: &[InferredColumn],
) -> String {
    let declarations: Vec<String> = mappings
        .iter()
        .map(|mapping| {
            // By source position: `Id` and `ID` are two columns with their own types.
            let found = gogosql_abstractions::choice_for_source(
                inferred,
                mapping.source_index,
                &mapping.source_column,
            );
            let type_name = match found {
                Some(c) if c.type_name.as_deref().is_some_and(|t| !t.trim().is_empty()) => c
                    .type_name
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                Some(c) => dialect.column_type_name(c.kind),
                None => dialect.column_type_name(InferredColumnType::Text),
            };
            format!(
                "    {} {type_name}",
                dialect.quote_identifier(&mapping.target_column)
            )
        })
        .collect();
    format!(
        "CREATE TABLE {qualified_name} (\n{}\n)",
        declarations.join(",\n")
    )
}

/// Creates the missing target with exactly the statement [`create_table_statement`] previews.
/// A plain CREATE TABLE, after asking whether the table is there: IF NOT EXISTS is not SQL that
/// SQL Server or Oracle accept.
fn create_target(
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    qualified_name: &str,
    mappings: &[ColumnMapping],
    inferred: &[InferredColumn],
    cancel: &CancellationToken,
) -> GgsResult<()> {
    let statement = create_table_statement(dialect, qualified_name, mappings, inferred);
    execute(conn, &statement, &[], cancel).map(|_| ())
}

/// The kind and engine type of the target column each mapping writes, in mapping order; `None`
/// where the driver cannot say. The engine's type name goes with the kind: both timestamp and
/// timestamptz may arrive as the same kind, and each takes a different value. A column is found
/// by its exact name first, and only then ignoring case: `ID` and `id` may be two columns.
fn read_column_types(
    conn: &mut dyn DriverConnection,
    qualified_name: &str,
    mappings: &[ColumnMapping],
    cancel: &CancellationToken,
) -> GgsResult<Vec<Option<(ValueKind, String)>>> {
    let columns = match query(
        conn,
        &format!("SELECT * FROM {qualified_name} WHERE 1 = 0"),
        0,
        cancel,
    ) {
        Ok((columns, _)) => columns,
        Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
        // Without the types the values go in as read, which every engine but the strictly typed
        // ones accepts; the insert itself then says what it refuses.
        Err(_) => Vec::new(),
    };
    Ok(mappings
        .iter()
        .map(|m| {
            columns
                .iter()
                .find(|c| c.name == m.target_column)
                .or_else(|| {
                    columns
                        .iter()
                        .find(|c| c.name.eq_ignore_ascii_case(&m.target_column))
                })
                .map(|c| (c.kind, c.engine_type_name.clone()))
        })
        .collect())
}

/// The parts of a quoted, qualified name, unquoted: `"dw"."fact.sales"` gives `dw` and
/// `fact.sales`. A dot inside quotes belongs to the name.
fn name_parts(qualified_name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut close: Option<char> = None;
    let mut chars = qualified_name.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match close {
            Some(q) if c == q => {
                current.push(c);
                if chars.peek() == Some(&q) {
                    // A doubled closing quote stands for one, inside the name.
                    current.push(q);
                    chars.next();
                } else {
                    close = None;
                }
            }
            Some(_) => current.push(c),
            None => match c {
                '"' | '`' => {
                    close = Some(c);
                    current.push(c);
                }
                '[' => {
                    close = Some(']');
                    current.push(c);
                }
                '.' => parts.push(std::mem::take(&mut current)),
                _ => current.push(c),
            },
        }
    }
    parts.push(current);
    parts
        .iter()
        .map(|p| gogosql_sql::view_statement::unquote(p))
        .collect()
}

/// What an existing target says about its columns ([`crate::insertable::TargetColumns`]), from
/// its quoted, qualified name as an import gives it: a three-part name keeps its database, so
/// the probes read that database's catalogue. A target not there yet answers nothing.
fn target_columns(
    conn: &mut dyn DriverConnection,
    engine: gogosql_data::admin::Engine,
    dialect: &dyn Dialect,
    qualified_name: &str,
    cancel: &CancellationToken,
) -> GgsResult<crate::insertable::TargetColumns> {
    let parts = name_parts(qualified_name);
    let Some((table, rest)) = parts.split_last() else {
        return Ok(Default::default());
    };
    let (schema, database) = match rest {
        [] => (None, None),
        [schema] => (Some(schema.as_str()), None),
        [.., database, schema] => (Some(schema.as_str()), Some(database.as_str())),
    };
    crate::insertable::TargetColumns::read(
        conn,
        engine,
        dialect,
        &crate::insertable::TargetTable {
            database,
            schema,
            table,
        },
        cancel,
    )
}

/// The mappings of an import its existing target lets it write
/// ([`crate::insertable::TargetColumns::split`]), and the clause the INSERT needs. An upsert
/// keyed on a column left out is refused with its reason.
fn insertable_mappings(
    conn: &mut dyn DriverConnection,
    engine: gogosql_data::admin::Engine,
    dialect: &dyn Dialect,
    qualified_name: &str,
    mappings: Vec<ColumnMapping>,
    upsert_keys: &[String],
    cancel: &CancellationToken,
) -> GgsResult<(Vec<ColumnMapping>, Option<&'static str>)> {
    let target = target_columns(conn, engine, dialect, qualified_name, cancel)?;
    target.check_upsert_keys(engine, upsert_keys)?;
    let (keep, overriding) =
        target.split(engine, mappings.iter().map(|m| m.target_column.as_str()));
    let mappings = mappings
        .into_iter()
        .zip(keep)
        .filter_map(|(m, keep)| keep.then_some(m))
        .collect();
    Ok((mappings, overriding))
}

/// The parameterized INSERT every row of an import runs, built once.
fn insert_statement(
    dialect: &dyn Dialect,
    qualified_name: &str,
    mappings: &[ColumnMapping],
    overriding: Option<&str>,
) -> String {
    let columns: Vec<String> = mappings
        .iter()
        .map(|m| dialect.quote_identifier(&m.target_column))
        .collect();
    // The engine's own placeholder: @p0 is a syntax error on Oracle, DuckDB and ODBC.
    let placeholders: Vec<String> = (0..mappings.len())
        .map(|index| dialect.parameter_reference(&format!("p{index}")))
        .collect();
    format!(
        "INSERT INTO {qualified_name} ({}){} VALUES ({})",
        columns.join(", "),
        overriding.map(|o| format!(" {o}")).unwrap_or_default(),
        placeholders.join(", ")
    )
}

fn insert_row(
    conn: &mut dyn DriverConnection,
    dialect: &dyn Dialect,
    sql: &str,
    mappings: &[ColumnMapping],
    target_types: &[Option<(ValueKind, String)>],
    row: DataRow,
    cancel: &CancellationToken,
) -> GgsResult<()> {
    let mut params = Vec::with_capacity(mappings.len());
    for (index, mapping) in mappings.iter().enumerate() {
        let name = format!("p{index}");
        let value = match row.get(mapping.source_index) {
            Some(v) if !v.is_null() => {
                let target = target_types
                    .get(index)
                    .and_then(Option::as_ref)
                    .map(|(k, t)| (*k, t.as_str()));
                convert_for_column(v.clone(), target)
            }
            _ => Value::Null,
        };
        params.push((dialect.parameter_binding_name(&name), value));
    }
    // Values are always bound, never interpolated: an imported file is untrusted input, and a
    // value containing a quote would otherwise become executable SQL.
    execute(conn, sql, &params, cancel)
}

// ---- structure scripts ---------------------------------------------------------------------------

struct PlannedTable {
    index: usize,
    definition: Option<TableDefinition>,
    text: Option<String>,
}

struct PlannedDefinition {
    index: usize,
    text: String,
}

/// What a script holds, in the order it is written. Objects are referred to by their position in
/// the request.
#[derive(Default)]
struct ScriptPlan {
    tables: Vec<PlannedTable>,
    views: Vec<PlannedDefinition>,
    routines: Vec<PlannedDefinition>,
    /// The objects not wholly in the script, each once, with the first reason found.
    failures: Vec<(usize, GgsError)>,
    rows: HashMap<usize, u64>,
}

impl ScriptPlan {
    fn failure_of(&self, index: usize) -> Option<&GgsError> {
        self.failures
            .iter()
            .find_map(|(i, e)| (*i == index).then_some(e))
    }
}

/// Records that the object at `index` is not wholly in the script; an object already recorded
/// keeps its first reason, so it counts once.
fn record_failure(failures: &mut Vec<(usize, GgsError)>, index: usize, error: GgsError) {
    if !failures.iter().any(|(i, _)| *i == index) {
        failures.push((index, error));
    }
}

fn name_of(node: &MetadataNode) -> String {
    match node.schema_name.as_deref() {
        Some(s) if !s.is_empty() => format!("{s}.{}", node.name),
        _ => node.name.clone(),
    }
}

fn script_create(
    endpoint: &dyn TransferEndpoint,
    conn: &mut dyn DriverConnection,
    node: &MetadataNode,
) -> GgsResult<Option<String>> {
    if !endpoint.can_script(node, ScriptKind::Create) {
        return Ok(None);
    }
    Ok(endpoint
        .script(conn, node, ScriptKind::Create)?
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty()))
}

/// Reads every definition the script needs, and puts the objects in an order that runs.
fn plan_script(
    endpoint: &dyn TransferEndpoint,
    conn: &mut dyn DriverConnection,
    request: &ExportScriptRequest,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
) -> GgsResult<ScriptPlan> {
    let mut plan = ScriptPlan::default();
    let mut tables = Vec::new();
    let mut views = Vec::new();
    let mut routines = Vec::new();
    let total = request.objects.len();

    for (index, node) in request.objects.iter().enumerate() {
        cancel.check()?;
        report(
            context,
            Some(index as f64 / total as f64 / 2.0),
            "Transfer_ScriptingObject",
            vec![
                (index + 1).to_string(),
                total.to_string(),
                node.name.clone(),
            ],
        );
        let outcome = (|| -> GgsResult<()> {
            match node.kind {
                MetadataNodeKind::Table => {
                    // The table is written from its design, as the designer writes it, so that its
                    // foreign keys can be told apart and added once every table exists.
                    let definition = endpoint.table_definition(conn, node)?;
                    let text = if definition.is_none() {
                        script_create(endpoint, conn, node)?
                    } else {
                        None
                    };
                    if definition.is_none() && text.is_none() {
                        return Err(TransferError::ScriptNoDefinition.into());
                    }
                    tables.push(PlannedTable {
                        index,
                        definition,
                        text,
                    });
                    Ok(())
                }
                MetadataNodeKind::View
                | MetadataNodeKind::MaterializedView
                | MetadataNodeKind::Procedure
                | MetadataNodeKind::Function => match script_create(endpoint, conn, node)? {
                    None => Err(TransferError::ScriptKindUnsupported.into()),
                    Some(text) => {
                        let planned = PlannedDefinition { index, text };
                        if matches!(
                            node.kind,
                            MetadataNodeKind::Procedure | MetadataNodeKind::Function
                        ) {
                            routines.push(planned);
                        } else {
                            views.push(planned);
                        }
                        Ok(())
                    }
                },
                _ => Err(TransferError::ScriptKindNotScripted.into()),
            }
        })();
        match outcome {
            Ok(()) => {}
            Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
            // One object that cannot be read is said in the script and the result, and the rest of
            // the script is still written.
            Err(e) => record_failure(&mut plan.failures, index, e),
        }
    }

    let objects = &request.objects;
    // A table after the tables it points at, a view after the views it reads, a routine after the
    // routines it calls, functions before procedures.
    let table_edges = table_dependencies(&tables, objects);
    plan.tables = order_by_dependencies(tables, &table_edges);
    let view_edges = text_dependencies(&views, objects);
    plan.views = order_by_dependencies(views, &view_edges);
    routines.sort_by_key(|r| {
        if objects[r.index].kind == MetadataNodeKind::Function {
            0
        } else {
            1
        }
    });
    let routine_edges = text_dependencies(&routines, objects);
    plan.routines = order_by_dependencies(routines, &routine_edges);
    Ok(plan)
}

/// The tables each table of the script has a foreign key to, by position in `tables`: found by
/// looking each key's table up by name, never by comparing every pair.
fn table_dependencies(tables: &[PlannedTable], objects: &[MetadataNode]) -> Vec<Vec<usize>> {
    let by_name = names_index(tables.iter().map(|t| &objects[t.index]));
    tables
        .iter()
        .enumerate()
        .map(|(position, table)| {
            let mut edges = Vec::new();
            if let Some(definition) = &table.definition {
                for key in &definition.foreign_keys {
                    let Some(candidates) = by_name.get(&key.referenced_table.to_lowercase()) else {
                        continue;
                    };
                    edges.extend(candidates.iter().copied().filter(|&other| {
                        other != position
                            && match key.referenced_schema.as_deref() {
                                None | Some("") => true,
                                Some(s) => objects[tables[other].index]
                                    .schema_name
                                    .as_deref()
                                    .is_some_and(|o| o.eq_ignore_ascii_case(s)),
                            }
                    }));
                }
            }
            edges
        })
        .collect()
}

/// The positions of the objects by lower-cased name (several objects of different schemas may
/// share one).
fn names_index<'a>(objects: impl Iterator<Item = &'a MetadataNode>) -> HashMap<String, Vec<usize>> {
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, node) in objects.enumerate() {
        if !node.name.is_empty() {
            by_name
                .entry(node.name.to_lowercase())
                .or_default()
                .push(position);
        }
    }
    by_name
}

/// A character that belongs to an identifier when definitions are read for names.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '@')
}

/// The objects each definition names, by position in `items`. The engines do not all say what a
/// view or a routine depends on, so its text is read for the names of the other objects of the
/// script; a name inside a comment or a string counts too, which only moves an object earlier
/// than it had to be. Each text is split into lower-cased words once and every word is looked up
/// by hash, so the work grows with the length of the texts, not with the square of their number.
/// A name that is not a single word (it holds a space or a dot) is searched for in the text.
fn text_dependencies(items: &[PlannedDefinition], objects: &[MetadataNode]) -> Vec<Vec<usize>> {
    let by_name = names_index(items.iter().map(|d| &objects[d.index]));
    let (words, phrases): (Vec<_>, Vec<_>) = by_name
        .iter()
        .partition(|(name, _)| name.chars().all(is_word_char));
    let words: HashMap<&str, &Vec<usize>> = words
        .into_iter()
        .map(|(name, positions)| (name.as_str(), positions))
        .collect();
    items
        .iter()
        .enumerate()
        .map(|(position, item)| {
            let text = item.text.to_lowercase();
            let mut edges: Vec<usize> = Vec::new();
            for word in text.split(|c: char| !is_word_char(c)) {
                if let Some(positions) = words.get(word) {
                    edges.extend(positions.iter().copied().filter(|&o| o != position));
                }
            }
            for (name, positions) in &phrases {
                if mentions(&text, name) {
                    edges.extend(positions.iter().copied().filter(|&o| o != position));
                }
            }
            edges.sort_unstable();
            edges.dedup();
            edges
        })
        .collect()
}

/// Whether a lower-cased text names `name` as a whole word, for names [`text_dependencies`]
/// cannot look up as one word.
fn mentions(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    text.match_indices(name).any(|(start, m)| {
        let before = text[..start].chars().next_back();
        let after = text[start + m.len()..].chars().next();
        !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
    })
}

/// Puts items after the items they depend on, keeping their order otherwise. Items that depend on
/// each other in a circle stay in the order they came in.
fn order_by_dependencies<T>(items: Vec<T>, dependencies: &[Vec<usize>]) -> Vec<T> {
    let n = items.len();
    let mut order = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    let mut visiting = vec![false; n];

    fn visit(
        index: usize,
        dependencies: &[Vec<usize>],
        placed: &mut [bool],
        visiting: &mut [bool],
        order: &mut Vec<usize>,
    ) {
        if placed[index] || visiting[index] {
            return;
        }
        visiting[index] = true;
        for &other in dependencies.get(index).map_or(&[][..], Vec::as_slice) {
            if other != index && other < placed.len() {
                visit(other, dependencies, placed, visiting, order);
            }
        }
        visiting[index] = false;
        if !placed[index] {
            placed[index] = true;
            order.push(index);
        }
    }

    for index in 0..n {
        visit(index, dependencies, &mut placed, &mut visiting, &mut order);
    }
    let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// What the script's INSERTs of one table read and write. **The one rule** for which columns a
/// script fills is the shared insertable rule: [`crate::insertable::insertable_columns`] on the
/// table's design, or the same rule read from the catalogue
/// ([`crate::insertable::TargetColumns`]) for a table known only by its CREATE text, so neither
/// path writes a computed, generated or rowversion column.
struct TableData {
    /// The table the rows are read from.
    source: String,
    /// The table the statements insert into, each part quoted on its own.
    target: String,
    /// The columns read, quoted, or `*` when nothing narrower is known.
    select_list: String,
    /// The clause an "always" identity among those columns needs.
    overriding: Option<&'static str>,
    /// The switch that lets explicit identity values in, when an identity column is written.
    identity: Option<gogosql_data::admin::IdentityInsert>,
}

impl TableData {
    fn plan(
        conn: &mut dyn DriverConnection,
        admin: &gogosql_data::admin::EngineAdmin,
        engine: gogosql_data::admin::Engine,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        definition: Option<&TableDefinition>,
        cancel: &CancellationToken,
    ) -> GgsResult<Self> {
        let source = node
            .qualified_name
            .clone()
            .unwrap_or_else(|| dialect.quote_identifier(&node.name));
        // Each part quoted on its own, so a dot inside a name is not taken for a separator.
        let target = match node.schema_name.as_deref() {
            Some(s) if !s.is_empty() => format!(
                "{}.{}",
                dialect.quote_identifier(s),
                dialect.quote_identifier(&node.name)
            ),
            _ => dialect.quote_identifier(&node.name),
        };
        let identity = admin.identity_insert(dialect, &target);
        let (columns, overriding, writes_identity) = match definition {
            Some(design) => {
                let insertable = crate::insertable::insertable_columns(design, engine);
                let writes_identity = insertable.columns.iter().any(|c| c.identity.is_some());
                let columns: Vec<String> =
                    insertable.columns.iter().map(|c| c.name.clone()).collect();
                (columns, insertable.overriding, writes_identity)
            }
            None => {
                let (shape, _) = query(
                    conn,
                    &format!("SELECT * FROM {source} WHERE 1 = 0"),
                    0,
                    cancel,
                )?;
                let target_columns = crate::insertable::TargetColumns::read(
                    conn,
                    engine,
                    dialect,
                    &crate::insertable::TargetTable {
                        database: None,
                        schema: node.schema_name.as_deref().filter(|s| !s.is_empty()),
                        table: &node.name,
                    },
                    cancel,
                )?;
                let (keep, overriding) =
                    target_columns.split(engine, shape.iter().map(|c| c.name.as_str()));
                let columns: Vec<String> = shape
                    .into_iter()
                    .zip(keep)
                    .filter_map(|(c, keep)| keep.then_some(c.name))
                    .collect();
                let writes_identity = match &identity {
                    Some(identity) => {
                        let identities = identity_columns(conn, &identity.probe, cancel)?;
                        columns
                            .iter()
                            .any(|c| identities.iter().any(|i| i.eq_ignore_ascii_case(c)))
                    }
                    None => false,
                };
                (columns, overriding, writes_identity)
            }
        };
        let select_list = if columns.is_empty() {
            "*".to_string()
        } else {
            columns
                .iter()
                .map(|c| dialect.quote_identifier(c))
                .collect::<Vec<_>>()
                .join(", ")
        };
        Ok(Self {
            source,
            target,
            select_list,
            overriding,
            identity: identity.filter(|_| writes_identity),
        })
    }
}

/// The identity columns an [`gogosql_data::admin::IdentityInsert`] probe names; a probe the
/// server cannot answer means none, a cancel or a lost connection stops the caller.
fn identity_columns(
    conn: &mut dyn DriverConnection,
    probe: &str,
    cancel: &CancellationToken,
) -> GgsResult<Vec<String>> {
    cancel.check()?;
    match conn.query_strings(probe, &[]) {
        Ok(names) => Ok(names),
        Err(GgsError::Cancelled) => Err(GgsError::Cancelled),
        Err(e) if e.is_connection_lost() => Err(e),
        Err(_) => Ok(Vec::new()),
    }
}

/// Writes the script the plan describes.
fn write_script(
    file: File,
    endpoint: &dyn TransferEndpoint,
    conn: &mut dyn DriverConnection,
    request: &ExportScriptRequest,
    plan: &mut ScriptPlan,
    context: &dyn TaskContext,
    cancel: &CancellationToken,
) -> GgsResult<()> {
    let dialect = endpoint.dialect();
    let terminator = dialect.statement_terminator();
    let blank_line = format!("{NEW_LINE}{NEW_LINE}");
    let separator = dialect.script_separator();
    // After a statement the application generated, which ends with its terminator: a blank line
    // where the engine needs no more, GO on SQL Server. Oracle's slash is left out there, since
    // in an Oracle script a slash after a terminated statement runs it a second time.
    let after_statement = if terminator.is_empty() {
        blank_line.clone()
    } else {
        separator.clone()
    };
    let objects = &request.objects;
    let mut deferred_keys: Vec<String> = Vec::new();
    let data_file = file.try_clone()?;
    let mut writer = BufWriter::with_capacity(1 << 16, file);

    let put = |writer: &mut BufWriter<File>, text: &str| {
        writer.write_all(text.as_bytes()).map_err(GgsError::from)
    };
    let section = |writer: &mut BufWriter<File>, title: &str| {
        put(
            writer,
            &format!("-- {}{NEW_LINE}", crate::text::comment_text(title)),
        )
    };
    // A definition the engine returned: terminated if it is not, then followed by what lets the
    // next one run on its own. A PL/SQL unit always takes Oracle's slash, a plain statement that
    // already ends with a semicolon does not.
    let definition = |writer: &mut BufWriter<File>, text: &str, is_routine: bool| {
        let mut body = text.trim().to_string();
        if !terminator.is_empty() && !body.ends_with(terminator) {
            body.push_str(terminator);
        }
        let after = if !is_routine && terminator.is_empty() && body.ends_with(';') {
            &blank_line
        } else {
            &separator
        };
        put(writer, &format!("{body}{after}"))
    };

    put(
        &mut writer,
        &format!(
            "-- Structure of \"{}\", written by GoGoSql on {} UTC.{NEW_LINE}",
            crate::text::comment_text(&endpoint.descriptor().display_name),
            chrono::Utc::now().format("%Y-%m-%d %H:%M")
        ),
    )?;
    for (index, reason) in &plan.failures {
        put(
            &mut writer,
            &format!(
                "-- Not in this script: {}: {}{NEW_LINE}",
                crate::text::comment_text(&name_of(&objects[*index])),
                crate::text::comment_text(&reason.to_string())
            ),
        )?;
    }
    put(&mut writer, NEW_LINE)?;

    if request.include_drop {
        section(
            &mut writer,
            "Drop the objects, those that depend on others first",
        )?;
        let drop_order: Vec<usize> = plan
            .routines
            .iter()
            .rev()
            .map(|r| r.index)
            .chain(plan.views.iter().rev().map(|v| v.index))
            .chain(plan.tables.iter().rev().map(|t| t.index))
            .collect();
        for index in drop_order {
            let node = &objects[index];
            if !endpoint.can_script(node, ScriptKind::Drop) {
                continue;
            }
            match endpoint.script(conn, node, ScriptKind::Drop) {
                Ok(Some(drop)) => put(&mut writer, &format!("{}{after_statement}", drop.trim()))?,
                Ok(None) => {}
                Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
                // As for a definition: said in the script and the result, and the rest written.
                Err(e) => {
                    put(
                        &mut writer,
                        &format!(
                            "-- No DROP for {}: {}{NEW_LINE}",
                            crate::text::comment_text(&name_of(node)),
                            crate::text::comment_text(&e.to_string())
                        ),
                    )?;
                    record_failure(&mut plan.failures, index, e);
                }
            }
        }
    }

    if !plan.tables.is_empty() {
        section(&mut writer, "Tables")?;
    }
    for table in &plan.tables {
        let Some(design) = &table.definition else {
            definition(
                &mut writer,
                table.text.as_deref().unwrap_or_default(),
                false,
            )?;
            continue;
        };
        let bare = TableDefinition {
            foreign_keys: Vec::new(),
            indexes: if request.include_indexes {
                design.indexes.clone()
            } else {
                Vec::new()
            },
            ..design.clone()
        };
        let keys_afterwards = if request.include_foreign_keys && !design.foreign_keys.is_empty() {
            let with_keys = TableDefinition {
                foreign_keys: design.foreign_keys.clone(),
                ..bare.clone()
            };
            dialect
                .ddl()
                .generate_alter(dialect.as_ref(), &bare, &with_keys)
        } else {
            DdlScript::default()
        };
        // An engine that cannot add a foreign key to a table that exists declares it with the
        // table; the tables are already in an order where the table it points at comes first.
        let declare_inline = keys_afterwards.has_limitations();
        let create = if declare_inline {
            let with_keys = TableDefinition {
                foreign_keys: design.foreign_keys.clone(),
                ..bare.clone()
            };
            dialect.ddl().generate_create(dialect.as_ref(), &with_keys)
        } else {
            dialect.ddl().generate_create(dialect.as_ref(), &bare)
        };
        for statement in &create.statements {
            put(
                &mut writer,
                &format!("{}{after_statement}", statement.trim()),
            )?;
        }
        if !declare_inline {
            deferred_keys.extend(keys_afterwards.statements);
        }
    }

    if request.include_data && !plan.tables.is_empty() {
        section(&mut writer, "Data")?;
        writer.flush()?;
        // The statements are written by the SQL format itself, straight into the same file through
        // a second handle that shares its position; the script goes on after it. Each table gets
        // a sink of its own, so a table whose rows cannot be read is cut back out of the file
        // (to where its rows began) and the next one starts clean.
        let mut data_file = data_file;
        let options = SqlInsertDataFormat.create_options();
        let admin = gogosql_data::admin::for_provider(&dialect.provider_id());
        let engine = gogosql_data::admin::Engine::of(&dialect.provider_id());
        let count = plan.tables.len();
        for (position, table) in plan.tables.iter().enumerate() {
            let node = &objects[table.index];
            report(
                context,
                Some(0.5 + position as f64 / count as f64 / 2.0),
                "Transfer_ScriptingObject",
                vec![
                    (position + 1).to_string(),
                    count.to_string(),
                    node.name.clone(),
                ],
            );
            let start = data_file.stream_position()?;
            let written = (|| -> GgsResult<u64> {
                let data = TableData::plan(
                    conn,
                    &admin,
                    engine,
                    dialect.as_ref(),
                    node,
                    table.definition.as_ref(),
                    cancel,
                )?;
                let mut sink = crate::formats::sql_insert::SqlInsertSink::new(
                    Box::new(data_file.try_clone()?),
                    &options,
                    dialect.clone(),
                    None,
                    true,
                );
                sink.set_overriding(data.overriding);
                if let Some(identity) = &data.identity {
                    sink.statement(&identity.on)?;
                }
                let shared = std::cell::RefCell::new(&mut sink);
                // The table's own column names (not made unique): the statements insert into
                // those columns.
                let written = stream_query(
                    conn,
                    &format!("SELECT {} FROM {}", data.select_list, data.source),
                    request.max_rows,
                    request.batch_size,
                    false,
                    cancel,
                    &mut |schema| {
                        MultiTableDataSink::begin_table(
                            &mut **shared.borrow_mut(),
                            TableName {
                                display: &node.name,
                                quoted: Some(&data.target),
                            },
                            schema,
                            cancel,
                        )
                    },
                    &mut |b| MultiTableDataSink::write(&mut **shared.borrow_mut(), b, cancel),
                    &mut |_| {},
                )?;
                MultiTableDataSink::end_table(&mut sink, cancel)?;
                if let Some(identity) = &data.identity {
                    sink.statement(&identity.off)?;
                }
                MultiTableDataSink::complete(&mut sink, cancel)?;
                Ok(written)
            })();
            match written {
                Ok(written) => {
                    plan.rows.insert(table.index, written);
                }
                Err(GgsError::Cancelled) => return Err(GgsError::Cancelled),
                // The sink is gone (and flushed what it held): the table's half-written rows are
                // cut off, the reason said in their place, and the next table goes on.
                Err(e) => {
                    data_file.set_len(start)?;
                    data_file.seek(SeekFrom::Start(start))?;
                    data_file.write_all(
                        format!(
                            "-- No data for {}: {}{NEW_LINE}{NEW_LINE}",
                            crate::text::comment_text(&name_of(node)),
                            crate::text::comment_text(&e.to_string())
                        )
                        .as_bytes(),
                    )?;
                    record_failure(&mut plan.failures, table.index, e);
                }
            }
        }
        // SQL Server wants a view or a routine to start a batch of its own.
        if !terminator.is_empty() {
            put(&mut writer, separator.trim_start())?;
        }
    }

    if !plan.views.is_empty() {
        section(&mut writer, "Views")?;
    }
    for view in &plan.views {
        definition(&mut writer, &view.text, false)?;
    }
    if !plan.routines.is_empty() {
        section(&mut writer, "Routines")?;
    }
    for routine in &plan.routines {
        definition(&mut writer, &routine.text, true)?;
    }
    if !deferred_keys.is_empty() {
        section(
            &mut writer,
            "Foreign keys, once every table they join exists",
        )?;
        for statement in &deferred_keys {
            put(
                &mut writer,
                &format!("{}{after_statement}", statement.trim()),
            )?;
        }
    }
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_match_whole_words_only() {
        assert!(mentions("SELECT * FROM orders o", "orders"));
        assert!(mentions(
            &"select * from \"Orders\"".to_lowercase(),
            "orders"
        ));
        assert!(!mentions("SELECT * FROM orders_archive", "orders"));
        assert!(!mentions("SELECT * FROM my$orders", "orders"));
        assert!(!mentions("anything", ""));
    }

    #[test]
    fn dependencies_come_first_and_circles_keep_their_order() {
        let items = vec!["c", "a", "b"];
        // c depends on b, b on a.
        let ordered = order_by_dependencies(items, &[vec![2], vec![], vec![1]]);
        assert_eq!(ordered, ["a", "b", "c"]);
        let circle = order_by_dependencies(vec!["x", "y"], &[vec![1], vec![0]]);
        assert_eq!(circle, ["y", "x"]);
    }

    #[test]
    fn definitions_depend_on_the_names_they_mention() {
        let node = |name: &str| MetadataNode::new(name, name, MetadataNodeKind::View);
        let objects = vec![
            node("top"),
            node("Base"),
            node("order details"),
            node("base_archive"),
        ];
        let definition = |index: usize, text: &str| PlannedDefinition {
            index,
            text: text.into(),
        };
        let items = vec![
            definition(
                0,
                "create view top as select * from \"BASE\" join [order details] d",
            ),
            definition(1, "create view base as select * from base_archive"),
            definition(2, "create view [order details] as select 1"),
            definition(3, "create view base_archive as select 1"),
        ];
        let edges = text_dependencies(&items, &objects);
        assert_eq!(edges, vec![vec![1, 2], vec![3], vec![], vec![]]);
        let ordered: Vec<usize> = order_by_dependencies(items, &edges)
            .into_iter()
            .map(|d| d.index)
            .collect();
        assert_eq!(ordered, [3, 1, 2, 0]);
    }

    #[test]
    fn rejected_rows_keep_only_the_mapped_columns_in_mapping_order() {
        let mappings = vec![
            ColumnMapping {
                source_column: "c".into(),
                target_column: "x".into(),
                source_index: 2,
            },
            ColumnMapping {
                source_column: "a".into(),
                target_column: "y".into(),
                source_index: 0,
            },
        ];
        let row = vec![Value::Int(1), Value::Int(2), Value::Int(3), Value::Int(4)];
        let kept = mapped_values(&mappings, &row);
        assert_eq!(kept, vec![Value::Int(3), Value::Int(1)]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rejected.csv");
        let source = dir.path().join("source.csv");
        let mut file = RejectedRowsFile::create(&path, &source, false, &mappings).unwrap();
        file.write(7, "bad", &kept).unwrap();
        file.finish(1).unwrap();
        let empty = dir.path().join("none.csv");
        RejectedRowsFile::create(&empty, &source, false, &mappings)
            .unwrap()
            .finish(0)
            .unwrap();
        assert!(!empty.exists());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "row_number,reason,c,a\n7,bad,3,1\n"
        );
    }

    #[test]
    fn the_rejected_rows_file_never_replaces_or_removes_an_existing_file() {
        let mappings = vec![ColumnMapping {
            source_column: "a".into(),
            target_column: "a".into(),
            source_index: 0,
        }];
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("data.csv");
        std::fs::write(&source, "a\n1\n").unwrap();
        let code = |e: GgsError| match e {
            GgsError::Detailed(d) => d.code,
            _ => None,
        };
        // The source itself, even spelled another way.
        let spelled = dir.path().join(".").join("data.csv");
        let refused = RejectedRowsFile::create(&spelled, &source, true, &mappings);
        assert_eq!(
            code(refused.err().unwrap()).as_deref(),
            Some("GGS-TRF-0001")
        );
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "a\n1\n");
        // Another existing document: refused unless the user confirmed replacing it.
        let notes = dir.path().join("notes.csv");
        std::fs::write(&notes, "keep me").unwrap();
        let refused = RejectedRowsFile::create(&notes, &source, false, &mappings);
        assert_eq!(
            code(refused.err().unwrap()).as_deref(),
            Some("GGS-TRF-0002")
        );
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "keep me");
        // The same refusals are raised before the import changes anything.
        assert_eq!(
            code(RejectedRowsFile::check(&spelled, &source, true).unwrap_err()).as_deref(),
            Some("GGS-TRF-0001")
        );
        assert_eq!(
            code(RejectedRowsFile::check(&notes, &source, false).unwrap_err()).as_deref(),
            Some("GGS-TRF-0002")
        );
        assert!(RejectedRowsFile::check(&notes, &source, true).is_ok());
        // Confirmed: replaced, and kept even when no row was skipped.
        RejectedRowsFile::create(&notes, &source, true, &mappings)
            .unwrap()
            .finish(0)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&notes).unwrap(),
            "row_number,reason,a\n"
        );
        // A fresh name is free and next to the source.
        let fresh = fresh_rejected_rows_path(&source);
        assert_eq!(fresh, dir.path().join("data_rejected.csv"));
        std::fs::write(&fresh, "").unwrap();
        assert_eq!(
            fresh_rejected_rows_path(&source),
            dir.path().join("data_rejected_2.csv")
        );
    }

    #[test]
    fn file_names_are_valid_and_unique() {
        let sources = vec![
            ExportSource::Table {
                qualified_name: "a".into(),
                display_name: "dbo.orders".into(),
            },
            ExportSource::Table {
                qualified_name: "b".into(),
                display_name: "DBO.ORDERS".into(),
            },
            ExportSource::Query {
                sql: "x".into(),
                display_name: "a/b:c".into(),
            },
            ExportSource::Query {
                sql: "x".into(),
                display_name: " .. ".into(),
            },
            ExportSource::Query {
                sql: "x".into(),
                display_name: "con".into(),
            },
            ExportSource::Query {
                sql: "x".into(),
                display_name: "Com1.data".into(),
            },
            ExportSource::Query {
                sql: "x".into(),
                display_name: "console".into(),
            },
        ];
        let names = file_names_for(&sources, &crate::formats::CsvDataFormat);
        assert_eq!(
            names,
            [
                "dbo.orders.csv",
                "DBO.ORDERS_2.csv",
                "a_b_c.csv",
                "export.csv",
                "con_.csv",
                "Com1_.data.csv",
                "console.csv"
            ]
        );
    }

    #[test]
    fn duplicate_and_blank_column_names_are_made_unique() {
        let columns = vec![
            DriverColumn::new("id", "int", ValueKind::Int),
            DriverColumn::new("ID", "int", ValueKind::Int),
            DriverColumn::new(" ", "int", ValueKind::Int),
        ];
        assert_eq!(schema_of(&columns, true).names(), ["id", "ID_2", "column3"]);
        assert_eq!(schema_of(&columns, false).names(), ["id", "ID", "column3"]);
    }
}
