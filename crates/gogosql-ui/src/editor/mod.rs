//! The SQL text editor: colouring ([`highlight`]), pure text operations ([`text_ops`]), the
//! snippets menu ([`snippets`]), the text widget ([`code_view`]: carets, folding) and the editor
//! around it ([`code_editor`]).

pub mod clipboard;
pub mod code_editor;
pub mod code_view;
pub mod decorations;
pub mod highlight;
pub mod snippets;
pub mod text_ops;

pub use code_editor::{CodeEditor, Decorations, DropText, EditorEnv, EditorOutput, EditorSettings};
pub use highlight::Keywords;
