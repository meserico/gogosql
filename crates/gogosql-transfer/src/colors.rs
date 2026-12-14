//! The colours a format written for people to read (the HTML table) paints with.
//!
//! This crate owns no palette and spells no colour: the application's theme does. The caller
//! hands an [`ExportColors`] to the format it registers (Strategy configured by the composition
//! root); a format painting with colours exists only once a caller gave it some.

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
