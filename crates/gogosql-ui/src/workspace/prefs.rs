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

type FontJob = (String, super::file_job::FileJob<Result<Vec<u8>, String>>);

/// The editor font being read in the background, with the file it reads.
static FONT_JOB: Mutex<Option<FontJob>> = Mutex::new(None);

/// Installs the editor font once its background read finishes.
fn poll_font(ctx: &egui::Context) {
    let mut job = FONT_JOB.lock();
    let Some(done) = job.as_ref().and_then(|(_, j)| j.poll()) else {
        return;
    };
    let Some((file, _)) = job.take() else {
        return;
    };
    let mut fonts = crate::fonts::definitions();
    match done {
        Ok(bytes) => {
            fonts.font_data.insert(
                "user-mono".into(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                list.insert(0, "user-mono".into());
            }
        }
        Err(error) => {
            tracing::warn!(target: "gogosql_ui", "The editor font {file} could not be read: {error}")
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
            ctx.set_fonts(crate::fonts::definitions());
        } else {
            if previous.is_none() {
                // The app's own fonts meanwhile, at start-up.
                ctx.set_fonts(crate::fonts::definitions());
            }
            // Read off the UI thread; installed by `poll_font` when it arrives.
            let path = file.clone();
            let job = super::file_job::FileJob::spawn(ctx, move || {
                crate::results::file_io::read_limited(std::path::Path::new(&path), FONT_FILE_LIMIT)
                    .map_err(|e| e.to_string())
            });
            *FONT_JOB.lock() = Some((file, job));
        }
    }
    crate::workspace::keymap::install(&wanted.shortcuts);
    *applied = Some(wanted);
}
