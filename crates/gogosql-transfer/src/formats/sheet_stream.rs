//! The rows of a spreadsheet (Excel or Calc), streamed from a reader thread instead of loaded
//! whole: a million-row sheet is read with a few batches of rows in memory, for the import and
//! the preview alike.
//!
//! **Iterator** (GoF) over a **producer–consumer** pipe: the reader of a workbook borrows the
//! archive it reads from, so it cannot live inside the source between batches; it runs on its own
//! thread and hands over the header, then the rows, through a bounded channel. Dropping the
//! source stops the thread at its next row.

use crate::format::{check, invalid_operation};
use gogosql_abstractions::{
    CancellationToken, DataColumn, DataRow, DataSchema, GgsResult, Value, ValueKind,
};
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

/// How many rows wait in the pipe at most: enough to keep both sides busy, small enough that
/// memory does not grow with the sheet.
const PIPE_ROWS: usize = 1024;

enum Item {
    Columns(Vec<String>),
    Row(Vec<Value>),
}

/// What the reader thread hands rows over with.
pub(crate) struct RowSender {
    sender: SyncSender<GgsResult<Item>>,
}

impl RowSender {
    /// Hands over the column names; `false` when the source is gone and reading should stop.
    pub(crate) fn columns(&self, names: Vec<String>) -> bool {
        self.sender.send(Ok(Item::Columns(names))).is_ok()
    }

    /// Hands over one row; `false` when the source is gone and reading should stop.
    pub(crate) fn row(&self, cells: Vec<Value>) -> bool {
        self.sender.send(Ok(Item::Row(cells))).is_ok()
    }
}

/// The source side: the schema first, then the rows a batch at a time.
pub(crate) struct SheetStream {
    receiver: Receiver<GgsResult<Item>>,
    schema: Option<DataSchema>,
    finished: bool,
}

impl SheetStream {
    /// Starts `read` on a thread of its own. It sends the column names once, then each row;
    /// its error, if any, is what the source reports.
    pub(crate) fn spawn(read: impl FnOnce(&RowSender) -> GgsResult<()> + Send + 'static) -> Self {
        let (sender, receiver) = sync_channel(PIPE_ROWS);
        let rows = RowSender { sender };
        let spawned = std::thread::Builder::new()
            .name("gogosql-sheet-reader".into())
            .spawn(move || {
                if let Err(e) = read(&rows) {
                    let _ = rows.sender.send(Err(e));
                }
            });
        let receiver = match spawned {
            Ok(_) => receiver,
            Err(e) => {
                // No thread, no rows: the failure is the first thing the source reads.
                let (sender, receiver) = sync_channel(1);
                let _ = sender.send(Err(invalid_operation(e.to_string())));
                receiver
            }
        };
        Self {
            receiver,
            schema: None,
            finished: false,
        }
    }

    /// The sheet's columns, all text, waiting for the reader to have measured them.
    pub(crate) fn schema(&mut self) -> GgsResult<DataSchema> {
        if let Some(schema) = &self.schema {
            return Ok(schema.clone());
        }
        let names = match self.receiver.recv() {
            Ok(Ok(Item::Columns(names))) => names,
            Ok(Ok(Item::Row(_))) => {
                return Err(invalid_operation("The sheet sent rows before its columns."));
            }
            Ok(Err(e)) => {
                self.finished = true;
                return Err(e);
            }
            // The reader ended without a word: a sheet with nothing in it.
            Err(_) => {
                self.finished = true;
                Vec::new()
            }
        };
        let schema = DataSchema {
            columns: names
                .into_iter()
                .map(|name| DataColumn {
                    name,
                    kind: ValueKind::Text,
                    is_nullable: true,
                })
                .collect(),
        };
        self.schema = Some(schema.clone());
        Ok(schema)
    }

    /// Up to `size` rows, each as wide as the schema; `None` at the end of the sheet.
    pub(crate) fn read_batch(
        &mut self,
        size: usize,
        cancel: &CancellationToken,
    ) -> GgsResult<Option<Vec<DataRow>>> {
        let width = self.schema()?.columns.len();
        let mut batch = Vec::new();
        while !self.finished && batch.len() < size.max(1) {
            check(cancel)?;
            match self.receiver.recv() {
                Ok(Ok(Item::Row(mut cells))) => {
                    cells.resize(width, Value::Null);
                    batch.push(cells);
                }
                Ok(Ok(Item::Columns(_))) => {}
                Ok(Err(e)) => {
                    self.finished = true;
                    return Err(e);
                }
                Err(_) => self.finished = true,
            }
        }
        Ok(if batch.is_empty() { None } else { Some(batch) })
    }
}

/// Header names made unique ignoring case, by suffixing `_2`, `_3`, ...: two headers spelled
/// alike would key one column over the other.
pub(crate) fn unique_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut taken = HashSet::new();
    names
        .into_iter()
        .map(|name| {
            let mut candidate = name.clone();
            let mut n = 2;
            while !taken.insert(candidate.to_lowercase()) {
                candidate = format!("{name}_{n}");
                n += 1;
            }
            candidate
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_arrive_padded_and_errors_end_the_stream() {
        let mut stream = SheetStream::spawn(|out| {
            out.columns(vec!["a".into(), "b".into()]);
            out.row(vec![Value::Text("1".into())]);
            Err(invalid_operation("broken"))
        });
        let cancel = CancellationToken::new();
        assert_eq!(stream.schema().unwrap().columns.len(), 2);
        let first = stream.read_batch(1, &cancel).unwrap().unwrap();
        assert_eq!(first, vec![vec![Value::Text("1".into()), Value::Null]]);
        assert!(stream.read_batch(10, &cancel).is_err());
        assert!(stream.read_batch(10, &cancel).unwrap().is_none());
    }

    #[test]
    fn names_are_made_unique() {
        assert_eq!(
            unique_names(["a".to_string(), "A".into(), "a".into()]),
            ["a", "A_2", "a_3"]
        );
    }
}
