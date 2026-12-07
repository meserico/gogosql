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

/// Applies what changed since the last call.
pub fn apply(ctx: &egui::Context, settings: &UserSettings) {
    let e = &settings.ext;
    set_privacy(e.privacy_mode);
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
        let mut fonts = crate::fonts::definitions();
        if !wanted.font_file.trim().is_empty() {
            match std::fs::read(wanted.font_file.trim()) {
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
                    tracing::warn!(target: "gogosql_ui", "The editor font {} could not be read: {error}", wanted.font_file)
                }
            }
        }
        ctx.set_fonts(fonts);
    }
    crate::workspace::keymap::install(&wanted.shortcuts);
    *applied = Some(wanted);
}
