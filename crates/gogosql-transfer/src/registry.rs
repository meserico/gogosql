//! The explicit registry of transfer formats. Like the engines, formats
//! are registered by the composition root rather than discovered by scanning.

use crate::format::DataFormat;
use crate::formats::*;
use gogosql_abstractions::FormatId;
use std::sync::Arc;

pub struct FormatRegistry {
    formats: Vec<Arc<dyn DataFormat>>,
}

impl FormatRegistry {
    /// A registry of the given formats, ordered by their display key; a later format with the id of an earlier one replaces it.
    pub fn new(formats: Vec<Arc<dyn DataFormat>>) -> Self {
        let mut unique: Vec<Arc<dyn DataFormat>> = Vec::new();
        for format in formats {
            if let Some(slot) = unique
                .iter_mut()
                .find(|f| f.id().0.eq_ignore_ascii_case(&format.id().0))
            {
                *slot = format;
            } else {
                unique.push(format);
            }
        }
        unique.sort_by(|a, b| a.display_name_key().cmp(b.display_name_key()));
        Self { formats: unique }
    }

    /// Every format that needs no colours: all those this application ships but the HTML page,
    /// which paints with the palette [`Self::with_colors`] is given.
    pub fn with_defaults() -> Self {
        Self::new(default_formats())
    }

    /// Every format this application ships, the formats written for people to read painting
    /// with the caller's colours.
    pub fn with_colors(colors: crate::colors::ExportColors) -> Self {
        let mut formats = default_formats();
        formats.push(Arc::new(crate::formats::HtmlDataFormat::new(colors)));
        Self::new(formats)
    }

    /// Every registered format.
    pub fn formats(&self) -> &[Arc<dyn DataFormat>] {
        &self.formats
    }

    /// The formats that can be exported to.
    pub fn writable(&self) -> Vec<Arc<dyn DataFormat>> {
        self.formats
            .iter()
            .filter(|f| f.can_write())
            .cloned()
            .collect()
    }

    /// The formats that can be imported from.
    pub fn readable(&self) -> Vec<Arc<dyn DataFormat>> {
        self.formats
            .iter()
            .filter(|f| f.can_read())
            .cloned()
            .collect()
    }

    /// Finds a format by identifier, ignoring case.
    pub fn find(&self, id: &str) -> Option<Arc<dyn DataFormat>> {
        self.formats
            .iter()
            .find(|f| f.id().0.eq_ignore_ascii_case(id))
            .cloned()
    }

    pub fn find_id(&self, id: &FormatId) -> Option<Arc<dyn DataFormat>> {
        self.find(&id.0)
    }

    /// Guesses the format of a file from its extension; `None` when the extension is unknown.
    pub fn find_by_extension(&self, file_path: &str) -> Option<Arc<dyn DataFormat>> {
        if file_path.trim().is_empty() {
            return None;
        }
        let extension = std::path::Path::new(file_path).extension()?.to_str()?;
        let dotted = format!(".{extension}");
        self.formats
            .iter()
            .find(|f| {
                f.extensions()
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(&dotted))
            })
            .cloned()
    }
}

impl Default for FormatRegistry {
    fn default() -> Self {
        Self::with_defaults()
    }
}

/// The formats that need no colours, in registration order.
pub fn default_formats() -> Vec<Arc<dyn DataFormat>> {
    vec![
        Arc::new(CsvDataFormat),
        Arc::new(JsonDataFormat),
        Arc::new(ExcelDataFormat),
        Arc::new(OpenDocumentSpreadsheetFormat),
        Arc::new(XmlDataFormat),
        Arc::new(ParquetDataFormat),
        Arc::new(FixedWidthDataFormat),
        Arc::new(MarkdownDataFormat),
        Arc::new(SqlInsertDataFormat),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_ordered_by_their_display_key() {
        // The palette's values do not matter here; the application's theme supplies the real one.
        let palette = crate::colors::ExportColors {
            text: "text".into(),
            page: "page".into(),
            header: "header".into(),
            border: "border".into(),
            muted: "muted".into(),
        };
        let registry = FormatRegistry::with_colors(palette);
        let ids: Vec<String> = registry.formats().iter().map(|f| f.id().0).collect();
        assert_eq!(
            ids,
            [
                "csv", "fixed", "html", "json", "markdown", "ods", "parquet", "sql", "xlsx", "xml"
            ]
        );
        assert_eq!(registry.readable().len(), 7);
        assert_eq!(registry.writable().len(), 10);
        // Without a palette there is no format that paints.
        let plain = FormatRegistry::with_defaults();
        assert!(plain.find("html").is_none());
        assert_eq!(plain.writable().len(), 9);
    }

    #[test]
    fn a_format_is_found_by_id_and_by_extension() {
        let registry = FormatRegistry::with_defaults();
        assert_eq!(
            registry.find("CSV").map(|f| f.id().0).as_deref(),
            Some("csv")
        );
        assert_eq!(
            registry
                .find_by_extension("C:\\data\\x.TSV")
                .map(|f| f.id().0)
                .as_deref(),
            Some("csv")
        );
        assert_eq!(
            registry
                .find_by_extension("x.jsonl")
                .map(|f| f.id().0)
                .as_deref(),
            Some("json")
        );
        assert!(registry.find_by_extension("x.unknown").is_none());
        assert!(registry.find_by_extension("noextension").is_none());
        assert!(registry.find("nope").is_none());
    }
}
