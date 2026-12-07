//! GoGoSql localization: the application's strings in English, Italian, Spanish, French and
//! German, with a live language switch.
//!
//! The catalogue is a process-wide **Singleton** (GoF): every part of the UI reads the same
//! current culture, and the culture can change at runtime without restarting, which bumps
//! [`version`] so cached labels are rebuilt.
//!
//! The string tables are the flat JSON files in `resources/`, the source of truth, edited
//! directly and embedded at compile time.
//!
//! A string that shows a count chooses its words with a plural placeholder,
//! `{0, plural, one {# row} other {# rows}}`, resolved by [`trf`] with the CLDR rules of the
//! current culture ([`plural`]): a key stays one key whatever the count, and callers simply pass
//! the number.

mod format;
pub mod plural;

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;

pub use format::format_composite;

/// The shipped cultures, English first: it is the fallback for every missing key.
const SUPPORTED: [(&str, &str); 5] = [
    ("en", "English"),
    ("it", "Italiano"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
];

const SOURCES: [(&str, &str); 5] = [
    ("en", include_str!("../resources/en.json")),
    ("it", include_str!("../resources/it.json")),
    ("es", include_str!("../resources/es.json")),
    ("fr", include_str!("../resources/fr.json")),
    ("de", include_str!("../resources/de.json")),
];

type Table = HashMap<String, String>;

struct Catalog {
    tables: HashMap<&'static str, Table>,
    current: RwLock<&'static str>,
    version: AtomicU64,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let tables = SOURCES
            .iter()
            .map(|(code, json)| {
                // The JSON is embedded and checked by the tests; a broken file degrades to an
                // empty table (keys shown verbatim) rather than a crash at startup.
                let table: Table = serde_json::from_str(json).unwrap_or_default();
                (*code, table)
            })
            .collect();
        let initial = sys_locale::get_locale()
            .map(|locale| resolve_supported(&locale))
            .unwrap_or("en");
        Catalog {
            tables,
            current: RwLock::new(initial),
            version: AtomicU64::new(0),
        }
    })
}

/// Maps a requested culture (`it-CH`, `fr_FR`, `ja`) to the closest supported one: the culture
/// itself, then its parents, then English — as `ResolveSupported` did with `CultureInfo.Parent`.
fn resolve_supported(requested: &str) -> &'static str {
    let normalized = requested.replace('_', "-");
    let mut candidate = normalized.as_str();
    loop {
        if let Some((code, _)) = SUPPORTED
            .iter()
            .find(|(code, _)| code.eq_ignore_ascii_case(candidate))
        {
            return code;
        }
        match candidate.rfind('-') {
            Some(cut) => candidate = &candidate[..cut],
            None => return SUPPORTED[0].0,
        }
    }
}

/// Resolves a key in the current culture; a key missing there falls back to English, and a key
/// missing everywhere comes back as itself so the gap is obvious in the UI instead of an empty
/// label.
pub fn tr(key: &str) -> String {
    lookup(key).unwrap_or_else(|| key.to_owned())
}

fn lookup(key: &str) -> Option<String> {
    if key.is_empty() {
        return Some(String::new());
    }
    let catalog = catalog();
    let culture = *catalog.current.read();
    catalog
        .tables
        .get(culture)
        .and_then(|table| table.get(key))
        .or_else(|| catalog.tables.get("en").and_then(|table| table.get(key)))
        .cloned()
}

/// Whether a key exists in the neutral (English) catalogue.
pub fn key_exists(key: &str) -> bool {
    !key.is_empty()
        && catalog()
            .tables
            .get("en")
            .is_some_and(|table| table.contains_key(key))
}

/// Resolves a key and formats it with the composite format rules (`{0}`, `{1:N0}`,
/// `{0:0.##}`, `{0,8}`, `{{`/`}}`) using the current culture's number separators.
///
/// An argument that is itself a localization key — a failed task names the task by the key of
/// its title — is translated first; every other
/// argument, such as an engine's message, is left alone. A malformed template never fails: the
/// raw template is returned instead.
pub fn trf(key: &str, args: &[String]) -> String {
    let template = tr(key);
    if args.is_empty() {
        return template;
    }
    let localized: Vec<String> = args.iter().map(|arg| localize_argument(arg)).collect();
    format_composite(&template, &localized, &current_culture()).unwrap_or(template)
}

/// Translates an argument that names a resource key; anything else is returned as it came.
/// What looks like a key: short, no spaces, contains an underscore.
pub fn localize_argument(argument: &str) -> String {
    let length = argument.chars().count();
    if length == 0 || length >= 80 || argument.contains(' ') || !argument.contains('_') {
        return argument.to_owned();
    }
    match lookup(argument) {
        Some(translated)
            if !translated.is_empty()
                && translated != argument
                && !translated.contains(argument) =>
        {
            translated
        }
        _ => argument.to_owned(),
    }
}

/// Switches the active culture. An unsupported culture resolves to its closest supported parent
/// or to English. [`version`] is bumped only when the culture actually changes.
pub fn set_culture(code: &str) {
    let catalog = catalog();
    let resolved = resolve_supported(code);
    let mut current = catalog.current.write();
    if *current != resolved {
        *current = resolved;
        catalog.version.fetch_add(1, Ordering::SeqCst);
    }
}

/// The two-letter code of the active culture.
pub fn current_culture() -> String {
    (*catalog().current.read()).to_owned()
}

/// The shipped cultures as `(code, native name)`, English first.
pub fn supported_cultures() -> Vec<(&'static str, &'static str)> {
    SUPPORTED.to_vec()
}

/// A counter bumped on every culture change, so the UI can tell when to rebuild its labels.
pub fn version() -> u64 {
    catalog().version.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;
    use std::collections::BTreeSet;

    fn table(code: &str) -> &'static Table {
        catalog().tables.get(code).expect("table")
    }

    /// The argument indices a value uses (plain and plural placeholders alike).
    fn placeholders(value: &str) -> BTreeSet<String> {
        let pattern = Regex::new(r"\{(\d+)\s*[,:}]").unwrap();
        pattern
            .captures_iter(value)
            .map(|c| c[1].to_owned())
            .collect()
    }

    /// Every value formats with numeric arguments in its own culture: a malformed plural
    /// placeholder (no `other`, unknown keyword, unbalanced brace) fails here.
    #[test]
    fn every_template_is_well_formed() {
        let args: Vec<String> = (0..10).map(|n| n.to_string()).collect();
        for (code, _) in SOURCES {
            for (key, value) in table(code) {
                if value.contains(", plural,") {
                    assert!(
                        format_composite(value, &args, code).is_some(),
                        "{code}: {key} is malformed"
                    );
                }
            }
        }
    }

    #[test]
    fn counts_agree_in_every_language() {
        let cases = [
            ("en", ["0 rows", "1 row", "2 rows", "1000000 rows"]),
            ("it", ["0 righe", "1 riga", "2 righe", "1000000 righe"]),
            ("es", ["0 filas", "1 fila", "2 filas", "1000000 filas"]),
            ("fr", ["0 ligne", "1 ligne", "2 lignes", "1000000 lignes"]),
            ("de", ["0 Zeilen", "1 Zeile", "2 Zeilen", "1000000 Zeilen"]),
        ];
        for (code, expected) in cases {
            let template = &table(code)["Results_RowCount"];
            for (count, want) in ["0", "1", "2", "1000000"].iter().zip(expected) {
                let got = format_composite(template, &[(*count).to_owned()], code).unwrap();
                assert_eq!(got, want, "{code} {count}");
            }
        }
    }

    #[test]
    fn every_file_parses_and_english_is_complete() {
        for (code, json) in SOURCES {
            let parsed: Result<Table, _> = serde_json::from_str(json);
            assert!(parsed.is_ok(), "{code}.json does not parse");
        }
        assert!(table("en").len() >= 731);
    }

    #[test]
    fn every_neutral_key_is_translated() {
        let neutral = table("en");
        for language in ["it", "es", "fr", "de"] {
            let translated = table(language);
            let missing: Vec<_> = neutral
                .keys()
                .filter(|key| !translated.contains_key(*key))
                .collect();
            assert!(
                missing.is_empty(),
                "Missing '{language}' translations: {missing:?}"
            );
        }
    }

    #[test]
    fn placeholders_match_the_neutral_culture() {
        let neutral = table("en");
        for language in ["it", "es", "fr", "de"] {
            let translated = table(language);
            for (key, english) in neutral {
                if let Some(localized) = translated.get(key) {
                    assert_eq!(
                        placeholders(english),
                        placeholders(localized),
                        "{language}: {key}"
                    );
                }
            }
        }
    }

    #[test]
    fn unsupported_culture_falls_back_to_english() {
        assert_eq!(resolve_supported("ja-JP"), "en");
    }

    #[test]
    fn regional_culture_resolves_to_its_parent() {
        assert_eq!(resolve_supported("it-CH"), "it");
        assert_eq!(resolve_supported("fr_FR"), "fr");
        assert_eq!(resolve_supported("DE"), "de");
    }

    #[test]
    fn unknown_key_is_returned_verbatim() {
        assert_eq!(tr("Missing_Key"), "Missing_Key");
        assert_eq!(tr(""), "");
    }

    #[test]
    fn culture_switch_and_argument_translation() {
        // A single test touches the global culture so parallel tests cannot race on it.
        set_culture("en");
        let before = version();
        set_culture("en");
        assert_eq!(version(), before, "same culture must not bump the version");

        set_culture("it-IT");
        assert_eq!(current_culture(), "it");
        assert!(version() > before);
        assert_eq!(tr("About_System"), "Sistema");

        // A key argument is translated; free text is left alone.
        assert_eq!(localize_argument("About_System"), "Sistema");
        assert_eq!(localize_argument("near \"FROM\""), "near \"FROM\"");
        assert_eq!(localize_argument("Not_A_Key"), "Not_A_Key");

        let text = format_composite("{0:N0}", &["1234567".into()], "it").unwrap();
        assert_eq!(text, "1.234.567");

        set_culture("en");
        assert_eq!(tr("About_System"), "System");
    }

    /// Every key the crates name by literal (in `t`/`tf`/`tr`/`trf` calls, or as any string
    /// literal shaped like a key whose prefix is a known resource family) exists in every
    /// language.
    #[test]
    fn every_key_referenced_by_the_crates_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let english = table("en");
        let families: BTreeSet<&str> = english
            .keys()
            .filter_map(|k| k.split_once('_').map(|(p, _)| p))
            .collect();
        let call =
            Regex::new(r#"\b(?:t|tf|tr|trf|tf_strings)\(\s*"([A-Z][A-Za-z0-9]*_[A-Za-z0-9_]+)""#)
                .unwrap();
        let literal = Regex::new(r#""([A-Z][A-Za-z0-9]*)_([A-Z][a-z][A-Za-z0-9_]*)""#).unwrap();
        // Literals that only tests use, never shown to the user.
        let ignored = [
            "Error_X",
            "Missing_Key",
            "Not_A_Key",
            "Provider_Fake",
            "Secrets_Test",
            "Test_Task",
            "Count_Orders",
        ];
        let mut missing = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") {
                        stack.push(path);
                    }
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap_or_default();
                let mut keys: Vec<String> = call
                    .captures_iter(&source)
                    .map(|c| c[1].to_owned())
                    .collect();
                for c in literal.captures_iter(&source) {
                    if families.contains(&c[1]) {
                        keys.push(format!("{}_{}", &c[1], &c[2]));
                    }
                }
                for key in keys {
                    if ignored.contains(&key.as_str()) || key == "Validation_Choose" {
                        continue;
                    }
                    for (code, _) in SOURCES {
                        if !table(code).contains_key(&key) {
                            missing.insert(format!("{code}: {key} ({})", path.display()));
                        }
                    }
                }
            }
        }
        assert!(
            missing.is_empty(),
            "keys missing from the resources: {missing:#?}"
        );
    }
}
