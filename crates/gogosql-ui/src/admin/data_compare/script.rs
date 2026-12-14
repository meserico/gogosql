//! The statements of one kind (inserts, updates or deletes) of a data compare's sync script,
//! spooled to a temporary file as they are produced, so a comparison of millions of rows keeps
//! only a count, a size and a short preview in memory.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};

/// Statements kept in memory per kind, for the MCP tool's preview.
pub(crate) const PREVIEW: usize = 200;

/// The text that ends each statement in the script.
pub(crate) const END: &str = ";\n";

pub(crate) struct ScriptPart {
    writer: Option<BufWriter<File>>,
    file: Option<File>,
    pub(crate) count: usize,
    /// Bytes of the spooled text, terminators included.
    pub(crate) bytes: u64,
    pub(crate) preview: Vec<String>,
}

impl ScriptPart {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            writer: Some(BufWriter::new(tempfile::tempfile()?)),
            file: None,
            count: 0,
            bytes: 0,
            preview: Vec::new(),
        })
    }

    pub(crate) fn push(&mut self, statement: String) -> io::Result<()> {
        let w = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("script already finished"))?;
        w.write_all(statement.as_bytes())?;
        w.write_all(END.as_bytes())?;
        self.count += 1;
        self.bytes += (statement.len() + END.len()) as u64;
        if self.preview.len() < PREVIEW {
            self.preview.push(statement);
        }
        Ok(())
    }

    /// Flushes the spool; the part is read from then on.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if let Some(w) = self.writer.take() {
            self.file = Some(w.into_inner().map_err(|e| e.into_error())?);
        }
        Ok(())
    }

    /// Copies the spooled text to `out`.
    pub(crate) fn copy_into(&self, out: &mut File) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let mut f = file.try_clone()?;
        f.seek(SeekFrom::Start(0))?;
        io::copy(&mut f.take(self.bytes), out)?;
        Ok(())
    }

    /// Appends the spooled text to `out`.
    pub(crate) fn read_into(&self, out: &mut String) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        // A cloned handle shares the file, so the outcome can be read through `&self`.
        let mut f = file.try_clone()?;
        f.seek(SeekFrom::Start(0))?;
        f.take(self.bytes).read_to_string(out)?;
        Ok(())
    }
}
