//! Fonts: Inter for the interface, Cascadia Mono for SQL, and the Phosphor icon font as a fallback so
//! icons mix into ordinary labels.
//!
//! Scripts the bundled fonts lack (CJK, Hangul, Arabic, Hebrew, Thai, Devanagari) fall back to
//! system fonts found once per process: one face per script, memory-mapped rather than read,
//! so only the pages egui actually touches (character map, the glyphs drawn) become resident.

use egui::{FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub(crate) const INTER_REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");
pub(crate) const INTER_BOLD: &[u8] = include_bytes!("../assets/fonts/Inter-Bold.ttf");
// The bundled Inter and Cascadia files are subset to drop their Private Use Area glyphs: Inter
// maps some of the codepoints Phosphor uses, and being first in the family it shadowed icons.
pub(crate) const CASCADIA_MONO: &[u8] = include_bytes!("../assets/fonts/CascadiaMono.ttf");

/// The font definitions the whole application uses.
pub fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(INTER_REGULAR)),
    );
    fonts.font_data.insert(
        "inter-semibold".into(),
        Arc::new(FontData::from_static(INTER_SEMIBOLD)),
    );
    fonts.font_data.insert(
        "inter-bold".into(),
        Arc::new(FontData::from_static(INTER_BOLD)),
    );
    fonts.font_data.insert(
        "cascadia".into(),
        Arc::new(FontData::from_static(CASCADIA_MONO)),
    );

    // egui's own fonts stay behind ours as fallbacks (emoji, symbols Inter lacks).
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

    let mut proportional = vec!["inter".to_string()];
    proportional.extend(defaults_prop.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Proportional, proportional);

    let mut monospace = vec!["cascadia".to_string()];
    monospace.extend(defaults_mono.iter().cloned());
    fonts.families.insert(FontFamily::Monospace, monospace);

    let mut semibold = vec!["inter-semibold".to_string()];
    semibold.extend(defaults_prop.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), semibold);

    let mut bold = vec!["inter-bold".to_string()];
    bold.extend(defaults_prop.iter().cloned());
    fonts.families.insert(FontFamily::Name("bold".into()), bold);

    // System faces for other scripts go last in every family: only characters nothing above
    // can draw reach them.
    for (name, data) in system_fallbacks() {
        fonts.font_data.insert(name.clone(), data.clone());
        for list in fonts.families.values_mut() {
            list.push(name.clone());
        }
    }

    // Icons resolve in every family, so an icon can sit inside a bold header or a code cell.
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    for family in [
        FontFamily::Monospace,
        FontFamily::Name("semibold".into()),
        FontFamily::Name("bold".into()),
    ] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.insert(1.min(list.len()), "phosphor".into());
        }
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
