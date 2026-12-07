//! The code editor widget that replaced egui's `TextEdit` for SQL: several carets, column
//! selections and code folding. The logic is pure and tested on strings ([`cursors`], [`edit`],
//! [`folding`], [`history`]); [`widget`] draws it and turns input into edits.

mod a11y;
pub mod cursors;
pub mod edit;
pub mod folding;
pub mod history;
pub mod widget;

pub use widget::{CodeView, ViewOutput, ViewParams};
