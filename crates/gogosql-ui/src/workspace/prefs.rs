//! Applies the appearance preferences: theme (system / light / dark), high contrast, interface
//! scale and the editor's font; installs the keyboard bindings. Called whenever the settings
//! change; cheap when nothing that matters did.

use gogosql_abstractions::{ThemeChoice, UserSettings};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);
static PRIVACY: AtomicBool = AtomicBool::new(false);

/// Whether privacy mode is on (published once per frame by [`apply`], so views that cannot
/// reach the settings can still hide hosts, ports, user names and connection names).
pub fn privacy() -> bool {
    PRIVACY.load(Ordering::Relaxed)
}

/// Sets the published privacy flag (tests and [`apply`]).
pub fn set_privacy(on: bool) {
    PRIVACY.store(on, Ordering::Relaxed);
}

/// Whether the high-contrast palettes are in force.
pub fn high_contrast() -> bool {
    HIGH_CONTRAST.load(Ordering::Relaxed)
}

pub use crate::theme::{HIGH_CONTRAST_DARK, HIGH_CONTRAST_LIGHT};

#[derive(Debug, Clone, PartialEq)]
struct Applied {
    theme: ThemeChoice,
    high_contrast: bool,
    reduce_motion: bool,
    scale: f32,
    font_file: String,
    shortcuts: std::collections::BTreeMap<String, String>,
}

static APPLIED: Mutex<Option<Applied>> = Mutex::new(None);

/// The largest editor font file read.
const FONT_FILE_LIMIT: u64 = 64 * 1024 * 1024;

type FontJob = (
    String,
    super::file_job::FileJob<Result<egui::epaint::text::Blob, String>>,
);

/// The editor font being read in the background, with the file it reads.
static FONT_JOB: Mutex<Option<FontJob>> = Mutex::new(None);

/// Why the chosen editor font file was refused, shown under its field in the preferences.
static FONT_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// The reason the chosen editor font file is not in use, if it was refused.
pub fn font_error() -> Option<String> {
    FONT_ERROR.lock().clone()
}

/// Checks that `bytes` hold a font the text renderer can load, with the same two parsers it
/// uses (the shaper and the outline reader): the renderer panics on a face it cannot parse, so
/// a text file, a web font or a truncated download must never reach it.
pub(crate) fn validate_font(font: &egui::epaint::text::Blob) -> Result<(), String> {
    if harfrust::Font::new(harfrust::font::Blob::from(std::sync::Arc::clone(font)), 0).is_none() {
        return Err(crate::i18n::t("Prefs_FontNotFont").to_string());
    }
    skrifa::FontRef::from_index(font.as_ref().as_ref(), 0)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Reads and checks the font file (on the background job).
fn read_font(path: &std::path::Path) -> Result<egui::epaint::text::Blob, String> {
    let bytes = crate::results::file_io::read_limited(path, FONT_FILE_LIMIT)
        .map_err(|e| crate::results::file_io::error_text(&e))?;
    let font: egui::epaint::text::Blob = std::sync::Arc::new(bytes);
    validate_font(&font)?;
    Ok(font)
}

/// The coded, localized message for a font file that cannot be used (GGS-PREF-0001).
fn font_error_text(file: &str, error: &str) -> String {
    format!(
        "GGS-PREF-0001: {}",
        crate::i18n::t("Prefs_FontInvalid")
            .replace("{0}", file)
            .replace("{1}", error)
    )
}

/// Installs the editor font once its background read finishes.
fn poll_font(ctx: &egui::Context) {
    let mut job = FONT_JOB.lock();
    let done = match job.as_ref().map(|(_, j)| j.poll()) {
        Some(super::file_job::JobPoll::Done(done)) => done,
        Some(super::file_job::JobPoll::Lost) => {
            Err(crate::i18n::t("Prefs_FileJobLost").to_string())
        }
        _ => return,
    };
    let Some((file, _)) = job.take() else {
        return;
    };
    let mut fonts = crate::fonts::definitions();
    match done {
        Ok(bytes) => {
            *FONT_ERROR.lock() = None;
            fonts.font_data.insert(
                "user-mono".into(),
                std::sync::Arc::new(egui::FontData::from_blob(bytes, 0)),
            );
            // The user's face replaces the bundled one for SQL, its keywords and comments too.
            for family in [
                egui::FontFamily::Monospace,
                crate::theme::mono_semibold_family(),
                crate::theme::mono_italic_family(),
            ] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.insert(0, "user-mono".into());
                }
            }
        }
        Err(error) => {
            tracing::warn!(target: "gogosql_ui", "GGS-PREF-0001: the editor font {file} is not used: {error}");
            *FONT_ERROR.lock() = Some(font_error_text(&file, &error));
        }
    }
    ctx.set_fonts(fonts);
}

/// Applies what changed since the last call.
pub fn apply(ctx: &egui::Context, settings: &UserSettings) {
    let e = &settings.ext;
    set_privacy(e.privacy_mode);
    poll_font(ctx);
    let mut applied = APPLIED.lock();
    // Called every frame: compared in place, cloned only when something changed.
    if applied.as_ref().is_some_and(|a| {
        a.theme == e.theme
            && a.high_contrast == e.high_contrast
            && a.reduce_motion == e.reduce_motion
            && a.scale == e.ui_scale.clamp(0.6, 2.5)
            && a.font_file == e.editor_font_file
            && a.shortcuts == e.shortcuts
    }) {
        return;
    }
    let wanted = Applied {
        theme: e.theme,
        high_contrast: e.high_contrast,
        reduce_motion: e.reduce_motion,
        scale: e.ui_scale.clamp(0.6, 2.5),
        font_file: e.editor_font_file.clone(),
        shortcuts: e.shortcuts.clone(),
    };
    let previous = applied.take();
    let restyled = previous
        .as_ref()
        .is_none_or(|p| p.high_contrast != wanted.high_contrast);
    if restyled {
        HIGH_CONTRAST.store(wanted.high_contrast, Ordering::Relaxed);
        // The styles are built from the palettes, so both are rebuilt.
        crate::theme::install(ctx);
    }
    // "Reduce motion" lives in the styles, so it is written again after they are rebuilt.
    if restyled
        || previous
            .as_ref()
            .is_none_or(|p| p.reduce_motion != wanted.reduce_motion)
    {
        crate::motion::set_reduced(ctx, wanted.reduce_motion);
    }
    ctx.set_theme(match wanted.theme {
        ThemeChoice::System => egui::ThemePreference::System,
        ThemeChoice::Light => egui::ThemePreference::Light,
        ThemeChoice::Dark => egui::ThemePreference::Dark,
    });
    if previous
        .as_ref()
        .is_none_or(|p| (p.scale - wanted.scale).abs() > f32::EPSILON)
    {
        ctx.set_zoom_factor(wanted.scale);
    }
    if previous
        .as_ref()
        .is_none_or(|p| p.font_file != wanted.font_file)
    {
        let file = wanted.font_file.trim().to_string();
        if file.is_empty() {
            *FONT_JOB.lock() = None;
            *FONT_ERROR.lock() = None;
            ctx.set_fonts(crate::fonts::definitions());
        } else {
            if previous.is_none() {
                // The app's own fonts meanwhile, at start-up.
                ctx.set_fonts(crate::fonts::definitions());
            }
            // Read off the UI thread; installed by `poll_font` when it arrives.
            let path = file.clone();
            let job = super::file_job::FileJob::spawn(ctx, move || {
                read_font(std::path::Path::new(&path))
            });
            *FONT_JOB.lock() = Some((file, job));
        }
    }
    crate::workspace::keymap::install(&wanted.shortcuts);
    *applied = Some(wanted);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_is_not_a_font() {
        let blob = |b: &[u8]| -> egui::epaint::text::Blob { std::sync::Arc::new(b.to_vec()) };
        assert!(validate_font(&blob(b"")).is_err());
        assert!(validate_font(&blob(b"SELECT 1;\nhello, this is a text file")).is_err());
        assert!(validate_font(&blob(&[0u8, 1, 0, 0, 0, 9, 0xff, 0xff])).is_err());
        assert!(validate_font(&blob(b"wOF2\0\x01\0\0")).is_err());
    }

    #[test]
    fn a_real_font_is_accepted() {
        let defs = crate::fonts::definitions();
        let data = defs.font_data.values().next().expect("a bundled font");
        assert!(validate_font(&data.font).is_ok());
    }

    #[test]
    fn a_garbage_file_is_refused_with_a_code() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "not a font").unwrap();
        let Err(error) = read_font(&path) else {
            panic!("a text file was taken for a font");
        };
        assert!(font_error_text("notes.txt", &error).starts_with("GGS-PREF-0001"));
    }
}
