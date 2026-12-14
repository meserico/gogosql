//! Importing a pasted connection string: which engine reads it, and the helpers the engines'
//! readers ([`crate::DatabaseProvider::import_connection_string`]) share.

use crate::errors;
use crate::registry::ProviderRegistry;
use gogosql_abstractions::connection_import::{KeywordPair, parse_keyword_string};
use gogosql_abstractions::{GgsError, GgsResult, ImportedConnection, ProviderId};

/// Reads a `keyword=value;` string, a malformed one as `GGS-CONN-0010`.
pub fn keyword_pairs(text: &str) -> GgsResult<Vec<KeywordPair>> {
    parse_keyword_string(text).map_err(errors::import_malformed)
}

/// A reader's result: `GGS-CONN-0011` when it filled nothing.
pub fn finish(imported: ImportedConnection) -> GgsResult<ImportedConnection> {
    if imported.is_empty() {
        Err(errors::import_nothing_recognised())
    } else {
        Ok(imported)
    }
}

/// Whether `error` only says the engine read nothing (no reader, nothing recognised), so another
/// engine's reading may be taken instead.
fn read_nothing(error: &GgsError) -> bool {
    matches!(error, GgsError::Detailed(d)
        if matches!(d.code.as_deref(), Some("GGS-CONN-0009" | "GGS-CONN-0011")))
}

impl ProviderRegistry {
    /// Reads `text` with every engine and picks one: the `preferred` engine (the one chosen in
    /// the editor) when the text names it or no other engine claims it, the one engine the text
    /// names beyond doubt otherwise, or the one engine that could read anything at all. Several
    /// engines naming it, or reading it when the preferred one cannot, is `GGS-CONN-0012`.
    pub fn import_connection_string(
        &self,
        preferred: Option<&ProviderId>,
        text: &str,
    ) -> GgsResult<(ProviderId, ImportedConnection)> {
        if text.trim().is_empty() {
            return Err(errors::import_nothing_recognised());
        }
        let mut own: Option<GgsResult<ImportedConnection>> = None;
        let mut claims = Vec::new();
        let mut readers = Vec::new();
        for provider in self.providers() {
            let id = provider.id();
            let result = provider.import_connection_string(text);
            if preferred == Some(&id) {
                own = Some(result);
                continue;
            }
            if let Ok(imported) = result {
                let name = gogosql_localization::tr(provider.display_name_key()).into_owned();
                if imported.unambiguous {
                    claims.push((id, imported, name));
                } else {
                    readers.push((id, imported, name));
                }
            }
        }
        let names = |list: &[(ProviderId, ImportedConnection, String)]| {
            list.iter()
                .map(|(.., n)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let own_error = match (own, preferred) {
            (Some(Ok(imported)), Some(id)) if imported.unambiguous || claims.is_empty() => {
                return Ok((id.clone(), imported));
            }
            (Some(Err(error)), _) if !read_nothing(&error) && claims.is_empty() => {
                return Err(error);
            }
            (Some(Err(error)), _) => Some(error),
            _ => None,
        };
        if claims.len() > 1 {
            return Err(errors::import_ambiguous(&names(&claims)));
        }
        if let Some((id, imported, _)) = claims.pop() {
            return Ok((id, imported));
        }
        match readers.len() {
            1 => {
                let (id, imported, _) = readers.remove(0);
                Ok((id, imported))
            }
            0 => Err(own_error.unwrap_or_else(errors::import_nothing_recognised)),
            _ => Err(errors::import_ambiguous(&names(&readers))),
        }
    }
}

/// The reading shared by the engines whose connection is a file: a `scheme:///path` URI with one
/// of `schemes`, a bare path, or `keyword=value;` pairs whose `Data Source` (`DataSource`,
/// `Filename`) names the file; `keyword` reads the engine's other pairs. A file with one of
/// `extensions` names the engine beyond doubt.
pub fn import_file_source(
    text: &str,
    schemes: &[&str],
    extensions: &[&str],
    parameter: &str,
    mut keyword: impl FnMut(&mut ImportedConnection, &KeywordPair),
) -> GgsResult<ImportedConnection> {
    use gogosql_abstractions::connection_import::ConnectionUri;
    let mut out = ImportedConnection::default();
    let file = |out: &mut ImportedConnection, key: &str, path: &str| {
        let path = path.trim();
        let lower = path.to_ascii_lowercase();
        out.unambiguous |= extensions.iter().any(|e| lower.ends_with(e));
        out.set(key, parameter, "Connection_DatabaseFile", path);
    };
    let text = text.trim();
    if let Some(uri) = ConnectionUri::parse(text) {
        if schemes.contains(&uri.scheme.as_str()) {
            out.unambiguous = true;
            file(&mut out, "path", &uri.location);
        }
        return finish(out);
    }
    if !text.contains('=') {
        file(&mut out, "path", text.trim_matches('"'));
        return finish(out);
    }
    for pair in keyword_pairs(text)? {
        match pair.normalized.as_str() {
            "data source" | "datasource" | "filename" => file(&mut out, &pair.key, &pair.value),
            _ => keyword(&mut out, &pair),
        }
    }
    finish(out)
}
