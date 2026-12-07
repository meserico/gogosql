//! The colours a format written for people to read (the HTML table) paints with.
//!
//! This crate owns no palette: the application's theme does. The caller hands an
//! [`ExportColors`] to the format it registers (Strategy configured by the composition root);
//! the only colours spelled here are the neutral black-on-white fallback a format falls back to
//! when no caller configured one, as in tests and command-line tools.

/// An `#rrggbb` colour, as CSS wants it.
pub type CssColor = String;

/// The colours of an exported document, each as CSS `#rrggbb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportColors {
    /// Body text.
    pub text: CssColor,
    /// The page background.
    pub page: CssColor,
    /// The table header band.
    pub header: CssColor,
    /// Table rules.
    pub border: CssColor,
    /// Secondary text: NULL cells.
    pub muted: CssColor,
}

impl ExportColors {
    /// The neutral fallback: black text and rules on white, grey for secondary text. Not a
    /// theme; the application replaces it with its print palette.
    pub fn neutral() -> Self {
        Self {
            text: "#000000".into(),
            page: "#ffffff".into(),
            header: "#ffffff".into(),
            border: "#000000".into(),
            muted: "#808080".into(),
        }
    }
}

impl Default for ExportColors {
    fn default() -> Self {
        Self::neutral()
    }
}
