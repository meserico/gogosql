//! Fonts: IBM Plex Sans for the interface, a bundled monospace font (OFL) for SQL and data, and the Phosphor icon
//! font as a fallback so icons mix into ordinary labels. Both families are under the SIL Open
//! Font License (`assets/fonts/OFL-*.txt`).
//!
//! Scripts the bundled fonts lack (CJK, Hangul, Arabic, Hebrew, Thai, Devanagari) fall back to
//! system fonts found once per process: one face per script, memory-mapped rather than read,
//! so only the pages egui actually touches (character map, the glyphs drawn) become resident.

use egui::{FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub(crate) const PLEX_REGULAR: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf");
const PLEX_MEDIUM: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-Medium.ttf");
pub(crate) const PLEX_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf");
// The bundled monospace files are subset to drop their Private Use Area glyphs (and their
// hinting, which egui does not use): their Powerline symbols sit on codepoints Phosphor uses,
// and being first in the family they shadowed icons. IBM Plex Sans is shipped unmodified (its
// licence reserves the name for unmodified files); none of its few private glyphs is an icon the
// app draws (`tests/ui_glyph_coverage.rs` checks the icons resolve to Phosphor).
pub(crate) const MONO_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
const MONO_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-SemiBold.ttf");
const MONO_ITALIC: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf");

/// The bundled faces: font name, data, and the family it heads (`None` for the built-in
/// proportional and monospace families).
const FACES: [(&str, &[u8], Option<&str>, bool); 6] = [
    ("plex", PLEX_REGULAR, None, false),
    ("plex-medium", PLEX_MEDIUM, Some("medium"), false),
    ("plex-semibold", PLEX_SEMIBOLD, Some("semibold"), false),
    ("jbmono", MONO_REGULAR, None, true),
    (
        "jbmono-semibold",
        MONO_SEMIBOLD,
        Some("mono-semibold"),
        true,
    ),
    ("jbmono-italic", MONO_ITALIC, Some("mono-italic"), true),
];

/// The font definitions the whole application uses.
pub fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    // egui's own fonts stay behind ours as fallbacks (emoji, symbols the bundled faces lack).
    let defaults_prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let defaults_mono = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    for (name, data, family, mono) in FACES {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(data)));
        let family = match (family, mono) {
            (Some(named), _) => FontFamily::Name(named.into()),
            (None, false) => FontFamily::Proportional,
            (None, true) => FontFamily::Monospace,
        };
        let mut list = vec![name.to_string()];
        if !mono {
            // The monospace font's geometric shapes and block elements (●, ▍) stand in for those
            // IBM Plex Sans lacks: the same data, so no memory is added.
            list.push("jbmono".to_string());
        }
        list.extend(
            if mono { &defaults_mono } else { &defaults_prop }
                .iter()
                .cloned(),
        );
        fonts.families.insert(family, list);
    }

    // System faces for other scripts go last in every family: only characters nothing above
    // can draw reach them.
    for (name, data) in system_fallbacks() {
        fonts.font_data.insert(name.clone(), data.clone());
        for list in fonts.families.values_mut() {
            list.push(name.clone());
        }
    }

    // Icons resolve in every family, right after the family's own face, so an icon can sit
    // inside a bold header or a code cell.
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    for list in fonts.families.values_mut() {
        list.retain(|f| f != "phosphor");
        list.insert(1.min(list.len()), "phosphor".into());
    }
    fonts
}

/// A script the bundled fonts cannot draw, a character that proves a face covers it, and the
/// font files (by file name, best first) that usually provide it on each platform.
struct Script {
    name: &'static str,
    sample: char,
    files: &'static [&'static str],
}

/// The scripts given a fallback face; a file already chosen for an earlier script is reused
/// when it covers a later one too (one CJK collection usually has Hangul).
const SCRIPTS: &[Script] = &[
    Script {
        name: "cjk",
        sample: '中',
        files: &[
            // Linux
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJK-VF.ttc",
            "NotoSansCJKsc-Regular.otf",
            "NotoSansCJKjp-Regular.otf",
            "SourceHanSans-Regular.ttc",
            "DroidSansFallbackFull.ttf",
            "DroidSansFallback.ttf",
            "wqy-microhei.ttc",
            "wqy-zenhei.ttc",
            // Windows
            "msyh.ttc",
            "YuGothR.ttc",
            "meiryo.ttc",
            "msgothic.ttc",
            "simsun.ttc",
            // macOS
            "PingFang.ttc",
            "Hiragino Sans GB.ttc",
            "STHeiti Light.ttc",
            "ヒラギノ角ゴシック W3.ttc",
        ],
    },
    Script {
        name: "hangul",
        sample: '한',
        files: &[
            "NotoSansKR-Regular.otf",
            "NanumGothic.ttf",
            "UnDotum.ttf",
            "malgun.ttf",
            "AppleSDGothicNeo.ttc",
        ],
    },
    Script {
        name: "arabic",
        sample: 'ع',
        files: &[
            "NotoSansArabic-Regular.ttf",
            "NotoNaskhArabic-Regular.ttf",
            "DejaVuSans.ttf",
            "segoeui.ttf",
            "SFArabic.ttf",
            "GeezaPro.ttc",
        ],
    },
    Script {
        name: "hebrew",
        sample: 'ש',
        files: &[
            "NotoSansHebrew-Regular.ttf",
            "DejaVuSans.ttf",
            "segoeui.ttf",
            "SFHebrew.ttf",
            "ArialHB.ttc",
        ],
    },
    Script {
        name: "thai",
        sample: 'ก',
        files: &[
            "NotoSansThai-Regular.ttf",
            "NotoSansThai-VF.ttf",
            "Waree.ttf",
            "leelawui.ttf",
            "Thonburi.ttc",
        ],
    },
    Script {
        name: "devanagari",
        sample: 'क',
        files: &[
            "NotoSansDevanagari-Regular.ttf",
            "NotoSansDevanagari-VF.ttf",
            "Lohit-Devanagari.ttf",
            "Nirmala.ttf",
            "Nirmala.ttc",
            "Kohinoor.ttc",
        ],
    },
];

/// The system faces standing in for [`SCRIPTS`], found and memory-mapped on first use and
/// shared by every later [`definitions`] call (Singleton): `(font name, data)`.
fn system_fallbacks() -> &'static [(String, Arc<FontData>)] {
    static FALLBACKS: OnceLock<Vec<(String, Arc<FontData>)>> = OnceLock::new();
    FALLBACKS.get_or_init(|| {
        let found = find_files(&font_dirs());
        // Faces already chosen: their path and data, so one file serves several scripts.
        let mut chosen: Vec<(PathBuf, Arc<FontData>)> = Vec::new();
        let mut out = Vec::new();
        for script in SCRIPTS {
            if chosen.iter().any(|(_, d)| covers(d, script.sample)) {
                continue;
            }
            let face = script.files.iter().find_map(|file| {
                let path = found
                    .iter()
                    .find(|p| p.file_name().is_some_and(|n| n == *file))?;
                let data = map(path)?;
                covers(&data, script.sample).then(|| (path.clone(), data))
            });
            if let Some((path, data)) = face {
                tracing::debug!(script = script.name, path = %path.display(), "fallback font");
                out.push((format!("fallback-{}", script.name), data.clone()));
                chosen.push((path, data));
            }
        }
        out
    })
}

/// Whether some installed fallback face can draw `c` (the bundled fonts aside).
pub fn has_system_fallback_for(c: char) -> bool {
    system_fallbacks().iter().any(|(_, d)| covers(d, c))
}

fn covers(data: &FontData, c: char) -> bool {
    skrifa::FontRef::from_index(data.font.as_ref().as_ref(), data.index)
        .is_ok_and(|f| skrifa::MetadataProvider::charmap(&f).map(c).is_some())
}

/// Maps a font file read-only. The file is not expected to change while the app runs (system
/// font folders); were it truncated, reading the mapping would fault, a risk every font
/// renderer that maps files accepts.
fn map(path: &Path) -> Option<Arc<FontData>> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: read-only mapping of a system font file; see the doc comment.
    let mmap = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(Arc::new(FontData::from_blob(Arc::new(mmap), 0)))
}

/// The folders system fonts live in on this platform.
fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        dirs.push(PathBuf::from(windir).join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Microsoft\\Windows\\Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        dirs.push("/System/Library/Fonts".into());
        dirs.push("/System/Library/Fonts/Supplemental".into());
        dirs.push("/Library/Fonts".into());
    } else {
        dirs.push("/usr/share/fonts".into());
        dirs.push("/usr/local/share/fonts".into());
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(&home).join(".local/share/fonts"));
            dirs.push(PathBuf::from(home).join(".fonts"));
        }
    }
    dirs
}

/// Every file under `dirs` (three levels deep at most) whose name is one of [`SCRIPTS`]' files.
/// Only directory entries are read, never the files themselves.
fn find_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let wanted = |name: &std::ffi::OsStr| SCRIPTS.iter().flat_map(|s| s.files).any(|f| name == *f);
    let mut found = Vec::new();
    let mut stack: Vec<(PathBuf, u8)> = dirs.iter().map(|d| (d.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < 3 {
                    stack.push((entry.path(), depth + 1));
                }
            } else if wanted(&entry.file_name()) {
                found.push(entry.path());
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use skrifa::MetadataProvider;

    /// The Private Use Area codepoints a face maps.
    fn private_use(data: &[u8]) -> Vec<u32> {
        let face = skrifa::FontRef::new(data).unwrap();
        face.charmap()
            .mappings()
            .map(|(c, _)| c)
            .filter(|c| (0xE000..=0xF8FF).contains(c))
            .collect()
    }

    /// Icons are drawn by Phosphor, which comes after each family's own face: a bundled face
    /// mapping an icon's codepoint would draw its own glyph instead.
    #[test]
    fn no_bundled_face_shadows_an_icon() {
        for face in [MONO_REGULAR, MONO_SEMIBOLD, MONO_ITALIC] {
            assert!(
                private_use(face).is_empty(),
                "the subset mono faces map no private glyph"
            );
        }
        // IBM Plex Sans ships unmodified; of its private glyphs only U+ECE0 is also a Phosphor
        // icon (DOT_OUTLINE), which the interface never draws.
        for face in [PLEX_REGULAR, PLEX_MEDIUM, PLEX_SEMIBOLD] {
            assert_eq!(private_use(face), [0xECE0, 0xEFCC, 0xF6D7, 0xF6D8]);
        }
        let mut stack = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("fonts.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !text.contains("DOT_OUTLINE"),
                        "{} draws U+ECE0",
                        path.display()
                    );
                }
            }
        }
    }
}
