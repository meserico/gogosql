//! What the editors of a stored object's source (view, routine, trigger) share: the code
//! editor's environment and the "Format" step, so one place owns how either works.

use crate::editor::code_editor::{CodeEditor, EditorEnv};
use crate::editor::highlight::Keywords;
use crate::state::AppState;
use gogosql_data::Session;
use std::sync::Arc;

/// The code editor's environment for an object of `session`; the splitter options are borrowed
/// from the dialect, never copied per frame.
pub fn editor_env<'a>(
    keywords: &'a Keywords,
    splitter: Option<&'a gogosql_abstractions::SplitterOptions>,
    session: &Arc<Session>,
    state: &AppState,
) -> EditorEnv<'a> {
    EditorEnv {
        keywords,
        splitter,
        session: Some(session.clone()).filter(|s| s.is_open()),
        show_line_numbers: state.settings.show_line_numbers,
        font_size: state.settings.editor_font_size,
        marked_line: None,
    }
}

/// The text laid out by the formatter, or `None` when formatting would leave nothing.
pub fn formatted(text: &str, dialect: &dyn gogosql_sql::Dialect) -> Option<String> {
    let laid_out = gogosql_sql::formatter::format(text, dialect);
    (!laid_out.trim().is_empty()).then_some(laid_out)
}

/// "Format": lays the editor's text out in `dialect`, keeping the caret; an empty result
/// never replaces the text.
pub fn format_editor(editor: &mut CodeEditor, dialect: &dyn gogosql_sql::Dialect) {
    if let Some(laid_out) = formatted(editor.text(), dialect) {
        editor.replace_text_keep_caret(laid_out);
    }
}
