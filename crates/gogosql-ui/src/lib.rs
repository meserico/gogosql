//! GoGoSql's user interface: an eframe/egui application with an egui_dock workspace. See `ARCHITECTURE.md` for the module layout
//! and how phase-2 features plug in.

pub mod accordion;
pub mod admin;
pub mod app;
pub mod commands;
pub mod docking;
pub mod documents;
pub mod editor;
pub mod file_dialogs;
pub mod fonts;
pub mod gestures;
pub mod i18n;
pub mod icons;
pub mod monitors;
pub mod motion;
pub mod overlays;
pub mod phase2;
pub mod results;
pub mod script_files;
pub mod shell;
pub mod state;
pub mod stores;
pub mod tasks;
pub mod theme;
pub mod tools;
pub mod widgets;
pub mod workbench;
pub mod workspace;

use gogosql_core::AppPaths;

const ICON_PNG: &[u8] = include_bytes!("../assets/gogosql-256.png");

/// The application icon, decoded once for the whole run (the window icon and the title bar
/// share it): unmultiplied RGBA, width, height.
pub fn icon_rgba() -> Option<&'static (Vec<u8>, u32, u32)> {
    static ICON: std::sync::OnceLock<Option<(Vec<u8>, u32, u32)>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let image = image::load_from_memory(ICON_PNG).ok()?.to_rgba8();
        let (w, h) = (image.width(), image.height());
        Some((image.into_raw(), w, h))
    })
    .as_ref()
}

/// The application icon as an egui image, for the title bar.
pub fn icon_image() -> Option<egui::ColorImage> {
    let (rgba, w, h) = icon_rgba()?;
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [*w as usize, *h as usize],
        rgba,
    ))
}

/// Starts the application and blocks until its window closes.
pub fn run() -> eframe::Result<()> {
    // A throwaway profile for scripted runs (screenshots, tests): nothing touches the user's own.
    let paths = match std::env::var_os("GOGOSQL_DATA_DIR") {
        Some(dir) => AppPaths::with_user_data_dir(dir),
        None => AppPaths::new(),
    };
    if let Err(error) = paths.ensure_created() {
        eprintln!("GoGoSql could not create its folders: {error}");
    }
    let _logging = gogosql_core::init_logging(&paths);
    tracing::info!("GoGoSql {} starting.", env!("CARGO_PKG_VERSION"));

    let stores = stores::Stores::open(&paths, gogosql_providers::registry());
    // A placement remembered on a monitor that is gone is brought back onto one that is there.
    let placement = stores
        .load_window_placement()
        .map(|p| monitors::clamp_to_monitors(p, &monitors::monitors()));
    let mut centered = placement.is_none();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("GoGoSql")
        .with_app_id("com.meserico.gogosql")
        .with_decorations(false)
        // Linux: the margin around the window is see-through, for the shadow the app draws.
        .with_transparent(crate::shell::window_frame::SUPPORTED)
        .with_resizable(true)
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([960.0, 600.0]);
    if let Some((p, keep_position)) = placement {
        // Placement is a preference: a size from a monitor that is gone still opens a window.
        viewport = viewport.with_inner_size([p.width.max(960.0), p.height.max(600.0)]);
        if keep_position && p.x > -10_000 && p.y > -10_000 {
            viewport = viewport.with_position([p.x as f32, p.y as f32]);
        }
        centered |= !keep_position;
        if p.is_maximized {
            viewport = viewport.with_maximized(true);
        }
    }
    if let Some((rgba, width, height)) = icon_rgba() {
        viewport = viewport.with_icon(egui::IconData {
            rgba: rgba.clone(),
            width: *width,
            height: *height,
        });
    }

    let options = eframe::NativeOptions {
        viewport,
        centered,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "GoGoSql",
        options,
        Box::new(move |cc| Ok(Box::new(app::GoGoSqlApp::new(cc, paths, stores)))),
    )
}
