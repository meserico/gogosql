//! Where each statement of a run came from in the editor buffer. A run may execute text that
//! differs from the buffer (parameters replaced, a SQLCMD script expanded); positions the engine
//! reports are in the executed text. This module is the one owner of the mapping back: an
//! error is underlined, and title / chart comments are read, only through it.

use crate::editor::code_editor::Revision;
use gogosql_abstractions::StatementInfo;
use gogosql_sql::params::{self, Splice};
use std::collections::HashMap;

/// The buffer range of one executed statement and the parameter splices made in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceSpan {
    /// Byte range of the statement in the buffer.
    pub start: usize,
    pub end: usize,
    /// Where the text sent with it starts (a statement of a batch starts further on).
    sent: usize,
    splices: Vec<Splice>,
}

impl SourceSpan {
    /// The buffer offset of an absolute offset into the executed text.
    fn buffer_offset(&self, executed: usize) -> usize {
        let relative = executed.saturating_sub(self.sent);
        self.sent + params::source_offset(&self.splices, relative)
    }
}

/// The statements of one run mapped to the buffer, by statement index. A statement that is not
/// in the buffer as such (a SQLCMD expansion) has no entry.
#[derive(Debug, Default)]
pub(super) struct RunSources {
    revision: Option<Revision>,
    spans: HashMap<usize, SourceSpan>,
}

impl RunSources {
    /// Statements taken from the buffer at `revision`, before any rewriting.
    pub fn from_buffer(revision: Revision, statements: &[StatementInfo]) -> Self {
        Self {
            revision: Some(revision),
            spans: statements
                .iter()
                .map(|s| {
                    let span = SourceSpan {
                        start: s.start_offset,
                        end: s.start_offset + s.length,
                        sent: s.start_offset,
                        splices: Vec::new(),
                    };
                    (s.index, span)
                })
                .collect(),
        }
    }

    /// Statements that do not come from the buffer (an expanded script).
    pub fn detached() -> Self {
        Self::default()
    }

    /// Records the splices made when the parameters of statement `index` were replaced.
    pub fn set_splices(&mut self, index: usize, splices: Vec<Splice>) {
        if let Some(span) = self.spans.get_mut(&index) {
            span.splices = splices;
        }
    }

    /// The buffer span of `statement` (sent on its own, or inside a batch), when the buffer is
    /// still the one the run started from.
    pub fn in_buffer(&self, statement: &StatementInfo, revision: Revision) -> Option<SourceSpan> {
        if self.revision != Some(revision) {
            return None;
        }
        let sent = self.spans.get(&statement.index)?;
        Some(SourceSpan {
            start: sent.buffer_offset(statement.start_offset),
            end: sent.buffer_offset(statement.start_offset + statement.length),
            ..sent.clone()
        })
    }

    /// The buffer range to underline for an error at `offset` (absolute in the executed text).
    pub fn error_span(span: &SourceSpan, buffer: &str, offset: Option<usize>) -> (usize, usize) {
        let offset = offset.map(|o| span.buffer_offset(o));
        crate::editor::decorations::error_span(buffer, (span.start, span.end), offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::StatementKind;
    use std::collections::HashMap;

    fn statement(index: usize, text: &str, start: usize) -> StatementInfo {
        StatementInfo {
            index,
            text: text.into(),
            start_offset: start,
            length: text.len(),
            start_line: 1,
            kind: StatementKind::Query,
        }
    }

    #[test]
    fn a_parameterised_non_ascii_statement_maps_its_error_back() {
        let buffer = "SELECT 1;\nSELECT :value, 'èè' FROM nope;";
        let start = buffer.find("SELECT :").unwrap();
        let source = statement(1, &buffer[start..buffer.len() - 1], start);
        let mut sources =
            RunSources::from_buffer((1, 0), &[statement(0, "SELECT 1", 0), source.clone()]);
        let found = params::find(&source.text, None);
        let values = HashMap::from([("value".to_string(), "'x'".to_string())]);
        let (text, splices) = params::substitute_mapped(&source.text, &found, &values);
        sources.set_splices(1, splices);
        let mut executed = source.clone();
        executed.length = text.len();
        executed.text = text;
        // The engine places the error at `nope` in the executed text.
        let at = executed.start_offset + executed.text.find("nope").unwrap();
        let span = sources.in_buffer(&executed, (1, 0)).expect("in buffer");
        let (s, e) = RunSources::error_span(&span, buffer, Some(at));
        assert_eq!(&buffer[s..e], "nope");
        // Every position of the executed text maps to a valid range (no panic).
        for o in executed.start_offset..=executed.start_offset + executed.length + 4 {
            let (s, e) = RunSources::error_span(&span, buffer, Some(o));
            assert!(buffer.is_char_boundary(s) && buffer.is_char_boundary(e) && s <= e);
        }
        // An edit since the run started: nothing is mapped.
        assert!(sources.in_buffer(&executed, (2, 0)).is_none());
        assert!(
            RunSources::detached()
                .in_buffer(&executed, (1, 0))
                .is_none()
        );
    }
}
