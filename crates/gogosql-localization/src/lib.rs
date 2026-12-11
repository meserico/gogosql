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

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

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

/// The tables live for the whole process (they sit in a `static`), so every lookup hands out a
/// `&'static str` without copying. The current culture is an index into [`SUPPORTED`] held in an
/// atomic: reading a label takes no lock and allocates nothing.
struct Catalog {
    /// One table per entry of [`SUPPORTED`], in the same order.
    tables: Vec<Table>,
    current: AtomicUsize,
    version: AtomicU64,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let tables = SOURCES
            .iter()
            .map(|(_, json)| {
                // The JSON is embedded and checked by the tests; a broken file degrades to an
                // empty table (keys shown verbatim) rather than a crash at startup.
                serde_json::from_str::<Table>(json).unwrap_or_default()
            })
            .collect();
        let initial = sys_locale::get_locale()
            .map(|locale| culture_index(resolve_supported(&locale)))
            .unwrap_or(0);
        Catalog {
            tables,
            current: AtomicUsize::new(initial),
            version: AtomicU64::new(0),
        }
    })
}

fn culture_index(code: &str) -> usize {
    SUPPORTED.iter().position(|(c, _)| *c == code).unwrap_or(0)
}

/// Maps a requested culture (`it-CH`, `fr_FR`, `ja`) to the closest supported one: the culture
/// itself, then its parents (the text before the last `-`), then English.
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
/// label. A found key borrows the static table: no allocation.
pub fn tr(key: &str) -> Cow<'static, str> {
    match lookup(key) {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(key.to_owned()),
    }
}

/// The text of a key as a `&'static str`, for labels drawn every frame: lock-free and
/// allocation-free for every key a table has. A key no table has (a gap the tests catch for
/// literals) is interned once so it can still be shown as itself; at most
/// [`MAX_INTERNED_MISSING`] such keys are kept, past that a placeholder is shown.
pub fn text(key: &str) -> &'static str {
    lookup(key).unwrap_or_else(|| intern_missing(key))
}

/// How many distinct missing keys [`text`] keeps: a bound on memory if a computed key goes wrong.
pub const MAX_INTERNED_MISSING: usize = 256;

fn intern_missing(key: &str) -> &'static str {
    static MISSING: OnceLock<std::sync::Mutex<std::collections::HashSet<&'static str>>> =
        OnceLock::new();
    let mut set = MISSING
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = set.get(key) {
        return found;
    }
    if set.len() >= MAX_INTERNED_MISSING {
        return "?";
    }
    let leaked: &'static str = Box::leak(key.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

/// The text of a key, or `None` when no culture has it. Lock-free and allocation-free.
pub fn lookup(key: &str) -> Option<&'static str> {
    if key.is_empty() {
        return Some("");
    }
    let catalog = catalog();
    let current = catalog.current.load(Ordering::Relaxed);
    catalog
        .tables
        .get(current)
        .and_then(|table| table.get(key))
        .or_else(|| catalog.tables.first().and_then(|table| table.get(key)))
        .map(String::as_str)
}

/// Whether a key exists in the neutral (English) catalogue.
pub fn key_exists(key: &str) -> bool {
    !key.is_empty()
        && catalog()
            .tables
            .first()
            .is_some_and(|table| table.contains_key(key))
}

/// Resolves a key and formats it with the composite format rules (`{0}`, `{1:N0}`,
/// `{0:0.##}`, `{0,8}`, `{{`/`}}`) using the current culture's number separators.
///
/// An argument marked by [`key_argument`] is translated first; every other argument, such as
/// an engine's message or an object name, is borrowed as it is. A malformed template never fails: the raw template is returned instead.
pub fn trf<S: AsRef<str>>(key: &str, args: &[S]) -> String {
    let template = tr(key);
    if args.is_empty() {
        return template.into_owned();
    }
    let localized: Vec<Cow<'_, str>> = args
        .iter()
        .map(|arg| localize_argument(arg.as_ref()))
        .collect();
    let localized: Vec<&str> = localized.iter().map(|arg| arg.as_ref()).collect();
    format_composite(&template, &localized, current_culture())
        .unwrap_or_else(|| template.into_owned())
}

/// Starts an argument that is a localization key rather than text: see [`key_argument`].
pub const KEY_ARGUMENT_MARK: char = '\u{1}';

/// Marks `key` as an argument to translate when the message is shown (a failed task names the
/// task by the key of its title). Only marked arguments are translated, so an object or file
/// name that happens to spell a key is shown as it is.
pub fn key_argument(key: &str) -> String {
    let mut marked = String::with_capacity(key.len() + 1);
    marked.push(KEY_ARGUMENT_MARK);
    marked.push_str(key);
    marked
}

/// Separates the arguments of a key argument made by [`key_argument_with`].
const KEY_ARGUMENT_SEPARATOR: char = '\u{2}';

/// Marks `key` as an argument to translate when the message is shown, formatted with its own
/// `args` (a failed task names the task by its title, which names the connection): see
/// [`key_argument`].
pub fn key_argument_with<S: AsRef<str>>(key: &str, args: &[S]) -> String {
    let mut marked = key_argument(key);
    for arg in args {
        marked.push(KEY_ARGUMENT_SEPARATOR);
        marked.push_str(arg.as_ref());
    }
    marked
}

/// Translates an argument made by [`key_argument`] or [`key_argument_with`] (an unknown key
/// shows as the key itself); any other argument is borrowed as it came.
pub fn localize_argument(argument: &str) -> Cow<'_, str> {
    let Some(marked) = argument.strip_prefix(KEY_ARGUMENT_MARK) else {
        return Cow::Borrowed(argument);
    };
    match marked.split_once(KEY_ARGUMENT_SEPARATOR) {
        Some((key, args)) => {
            let args: Vec<&str> = args.split(KEY_ARGUMENT_SEPARATOR).collect();
            Cow::Owned(trf(key, &args))
        }
        None => Cow::Borrowed(lookup(marked).unwrap_or(marked)),
    }
}

/// Switches the active culture. An unsupported culture resolves to its closest supported parent
/// or to English. [`version`] is bumped only when the culture actually changes.
pub fn set_culture(code: &str) {
    let catalog = catalog();
    let resolved = culture_index(resolve_supported(code));
    if catalog.current.swap(resolved, Ordering::SeqCst) != resolved {
        catalog.version.fetch_add(1, Ordering::SeqCst);
    }
}

/// Serializes tests that depend on the process-wide culture: tests run on parallel threads,
/// and one switching the culture would change the strings another is comparing.
static TEST_CULTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds the culture set by [`test_culture`] for one test; the previous culture comes back
/// when it is dropped.
pub struct CultureGuard {
    previous: &'static str,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for CultureGuard {
    fn drop(&mut self) {
        set_culture(self.previous);
    }
}

/// For tests: sets `code` as the culture and keeps every other test that calls this waiting
/// until the guard is dropped, so the strings a test reads cannot change under it.
pub fn test_culture(code: &str) -> CultureGuard {
    let lock = TEST_CULTURE.lock().unwrap_or_else(|e| e.into_inner());
    let previous = current_culture();
    set_culture(code);
    CultureGuard {
        previous,
        _lock: lock,
    }
}

/// The two-letter code of the active culture.
pub fn current_culture() -> &'static str {
    SUPPORTED[catalog().current.load(Ordering::Relaxed)].0
}

/// The shipped cultures as `(code, native name)`, English first.
pub fn supported_cultures() -> &'static [(&'static str, &'static str)] {
    &SUPPORTED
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
        &catalog().tables[culture_index(code)]
    }

    /// The argument indices a value uses (plain and plural placeholders alike).
    fn placeholders(value: &str) -> BTreeSet<String> {
        let pattern = Regex::new(r"\{(\d+)\s*[,:}]").unwrap();
        pattern
            .captures_iter(value)
            .map(|c| c[1].to_owned())
            .collect()
    }

    /// Every value with a placeholder formats with numeric arguments in its own culture: a
    /// stray brace or a malformed plural placeholder (no `other`, unknown keyword, unbalanced
    /// brace) fails here instead of `trf` silently showing the raw template.
    #[test]
    fn every_template_is_well_formed() {
        let args: Vec<String> = (0..10).map(|n| n.to_string()).collect();
        for (code, _) in SOURCES {
            for (key, value) in table(code) {
                if !placeholders(value).is_empty() {
                    assert!(
                        format_composite(value, &args, code).is_some(),
                        "{code}: {key} is malformed"
                    );
                }
            }
        }
    }

    /// The source files of the workspace, read by the check below.
    fn workspace_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_dir() && name != "target" && name != "vendor" {
                workspace_sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// A value with literal braces and no placeholder (`{table}`, `${name}`) does not format: it
    /// may be shown only through `t`/`tr`, never through `trf`/`tf`.
    #[test]
    fn values_with_literal_braces_are_never_formatted() {
        let literal: Vec<&str> = table("en")
            .iter()
            .filter(|(_, v)| v.contains(['{', '}']) && placeholders(v).is_empty())
            .map(|(k, _)| k.as_str())
            .collect();
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        workspace_sources(&crates, &mut files);
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            for line in text.lines().filter(|l| l.contains("tf(")) {
                for key in &literal {
                    assert!(
                        !line.contains(&format!("\"{key}\"")),
                        "{key} has literal braces but is formatted in {}",
                        file.display()
                    );
                }
            }
        }
    }

    #[test]
    fn counts_agree_in_every_language() {
        let cases = [
            ("en", ["0 rows", "1 row", "2 rows", "{} rows"]),
            ("it", ["0 righe", "1 riga", "2 righe", "{} righe"]),
            ("es", ["0 filas", "1 fila", "2 filas", "{} filas"]),
            ("fr", ["0 ligne", "1 ligne", "2 lignes", "{} lignes"]),
            ("de", ["0 Zeilen", "1 Zeile", "2 Zeilen", "{} Zeilen"]),
        ];
        for (code, expected) in cases {
            let template = &table(code)["Results_RowCount"];
            // `#` is grouped as `{0:N0}` groups it in the culture.
            let million = format_composite("{0:N0}", &["1000000"], code).unwrap();
            assert_ne!(million, "1000000", "{code}");
            for (count, want) in ["0", "1", "2", "1000000"].iter().zip(expected) {
                let want = want.replace("{}", &million);
                let got = format_composite(template, &[*count], code).unwrap();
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

    /// A found key borrows the static table: the same pointer twice, no copy.
    #[test]
    fn tr_borrows_the_static_table() {
        let _culture = test_culture("en");
        let first = tr("About_System");
        let second = tr("About_System");
        assert!(matches!(first, Cow::Borrowed(_)));
        assert_eq!(first.as_ptr(), second.as_ptr());
        assert_eq!(
            localize_argument("plain text").as_ptr(),
            "plain text".as_ptr()
        );
    }

    /// Micro-benchmark: a label lookup is a lock-free hash probe. A million lookups stay far
    /// under a second even in a debug build (a regression to a lock and a copy per call shows up
    /// as a several-fold slowdown in the printed figure).
    #[test]
    fn lookups_are_cheap() {
        let keys = ["About_System", "Results_RowCount", "Missing_Key"];
        let started = std::time::Instant::now();
        let mut total = 0usize;
        for i in 0..1_000_000 {
            total += lookup(keys[i % keys.len()]).map_or(0, str::len);
        }
        let elapsed = started.elapsed();
        eprintln!("1,000,000 lookups: {elapsed:?}");
        assert!(total > 0);
        assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    }

    #[test]
    fn unknown_key_is_returned_verbatim() {
        assert_eq!(tr("Missing_Key"), "Missing_Key");
        let first = text(&String::from("Missing_Key"));
        assert_eq!(first, "Missing_Key");
        assert_eq!(
            first.as_ptr(),
            text("Missing_Key").as_ptr(),
            "interned once"
        );
        assert_eq!(tr(""), "");
    }

    #[test]
    fn culture_switch_and_argument_translation() {
        // A single test changes the global culture; tests that compare two lookups hold the
        // same lock so the table cannot change between them.
        let _culture = test_culture("en");
        set_culture("en");
        let before = version();
        set_culture("en");
        assert_eq!(version(), before, "same culture must not bump the version");

        set_culture("it-IT");
        assert_eq!(current_culture(), "it");
        assert!(version() > before);
        assert_eq!(tr("About_System"), "Sistema");

        // A marked key argument is translated; free text is left alone, even when it spells
        // a key (a table named like one).
        assert_eq!(localize_argument(&key_argument("About_System")), "Sistema");
        assert_eq!(localize_argument("About_System"), "About_System");
        assert!(trf("Error_BackgroundTaskFailed", &["About_System"]).contains("About_System"));
        assert_eq!(localize_argument(&key_argument("Not_A_Key")), "Not_A_Key");
        assert_eq!(localize_argument("near \"FROM\""), "near \"FROM\"");
        assert_eq!(localize_argument("Not_A_Key"), "Not_A_Key");
        // A key argument with arguments of its own is formatted with them.
        assert_eq!(
            trf(
                "Error_BackgroundTaskFailed",
                &[key_argument_with("Connection_Opening", &["shop"])]
            ),
            "L'attività in background 'Connessione a shop…' non è riuscita."
        );

        let text = format_composite("{0:N0}", &["1234567"], "it").unwrap();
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
                    if ignored.contains(&key.as_str())
                        || key == "Validation_Choose"
                        || key.ends_with('_')
                    {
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

    /// The reverse check: every English key is named by some source file, so translators never
    /// maintain text nothing shows. A key is named by a string literal (`"Menu_File"`); the keys
    /// built at run time are covered by the prefixes below.
    #[test]
    fn every_key_is_used_by_the_crates() {
        // Keys built with `format!` from an enum's or a value's name: the prefix stands for the
        // whole family.
        const COMPUTED_PREFIXES: &[&str] = &[
            "ColumnType_",                // import wizard: `ColumnType_{inferred:?}`
            "Enum_ImportConflictPolicy_", // import wizard: `Enum_ImportConflictPolicy_{policy:?}`
            "Enum_ImportErrorPolicy_",    // import wizard: `Enum_ImportErrorPolicy_{policy:?}`
            "Enum_Recurrence_",           // scheduler: `Enum_Recurrence_{self:?}`
            "Sessions_Color_",            // work sessions page: `Sessions_Color_{index}`
        ];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let literal = Regex::new(r#""([A-Za-z][A-Za-z0-9]*_[A-Za-z0-9_]*)""#).unwrap();
        let mut named = std::collections::HashSet::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path
                        .file_name()
                        .is_some_and(|n| n != "target" && n != "vendor")
                    {
                        stack.push(path);
                    }
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap_or_default();
                named.extend(literal.captures_iter(&source).map(|c| c[1].to_owned()));
            }
        }
        let unused: BTreeSet<&String> = table("en")
            .keys()
            .filter(|key| !named.contains(key.as_str()))
            .filter(|key| !COMPUTED_PREFIXES.iter().any(|p| key.starts_with(p)))
            .collect();
        assert!(
            unused.is_empty(),
            "keys no source file names (remove them from all five files): {unused:#?}"
        );
    }
}
