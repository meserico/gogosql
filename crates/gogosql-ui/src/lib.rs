//! GoGoSql's user interface: an eframe/egui application with an egui_dock workspace. See `ARCHITECTURE.md` for the module layout
//! and how phase-2 features plug in.

pub mod accordion;
pub mod admin;
pub mod app;
pub mod color_picker;
pub mod commands;
pub mod docking;
pub mod documents;
pub mod editor;
pub mod engine_commands;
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
pub mod updates;
pub mod widgets;
pub mod workbench;
pub mod workspace;

const ICON_PNG: &[u8] = include_bytes!("../assets/gogosql-256.png");
/// The drawing for the smallest sizes (fewer, thicker shapes), and the largest size it is used at.
const SMALL_ICON_PNG: &[u8] = include_bytes!("../assets/gogosql-small-96.png");
const SMALL_ICON_MAX: f32 = 32.0;

/// An icon file as unmultiplied RGBA, width and height.
fn decode_icon(png: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let image = image::load_from_memory(png).ok()?.to_rgba8();
    let (w, h) = (image.width(), image.height());
    Some((image.into_raw(), w, h))
}

/// The application icon to paint `size` points wide, as a texture uploaded once per context:
/// the small drawing in the title bar, the large one on the welcome page and in the About
/// dialog.
pub fn icon_texture(ctx: &egui::Context, size: f32) -> Option<egui::TextureHandle> {
    let (name, png) = if size <= SMALL_ICON_MAX {
        ("gogosql-icon-small", SMALL_ICON_PNG)
    } else {
        ("gogosql-icon", ICON_PNG)
    };
    let id = egui::Id::unique(name);
    if let Some(texture) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(texture);
    }
    let options = egui::TextureOptions {
        mipmap_mode: Some(egui::TextureFilter::Linear),
        ..egui::TextureOptions::LINEAR
    };
    let (rgba, w, h) = decode_icon(png)?;
    let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    let texture = ctx.load_texture(name, image, options);
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    Some(texture)
}

/// Allocates a `size` square and paints the application icon in it (the brand spots).
pub fn show_logo(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
    if let Some(texture) = icon_texture(ui.ctx(), size) {
        egui::Image::new((texture.id(), rect.size())).paint_at(ui, rect);
    }
}

/// Starts the application and blocks until its window closes.
pub fn run() -> eframe::Result<()> {
    // A throwaway profile for scripted runs (screenshots, tests): nothing touches the user's own.
    let paths = crate::stores::app_paths();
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
    #[cfg(feature = "demo")]
    if let Some(size) = app::demo::window_size() {
        viewport = viewport.with_inner_size(size);
    }
    if cfg!(target_os = "macos") {
        // An empty icon keeps the application bundle's, which has the margin the Dock expects.
        viewport = viewport.with_icon(egui::IconData::default());
    } else if let Some((rgba, width, height)) = decode_icon(ICON_PNG) {
        viewport = viewport.with_icon(egui::IconData {
            rgba,
            width,
            height,
        });
    }

    let options = eframe::NativeOptions {
        viewport,
        centered,
        persist_window: false,
        persistence_path: stores::interface_memory_path(),
        ..Default::default()
    };
    let result = eframe::run_native(
        "GoGoSql",
        options,
        Box::new(move |cc| {
            let mut app = app::GoGoSqlApp::new(cc, paths, stores);
            app.start_updates();
            Ok(Box::new(app))
        }),
    );
    if let Err(error) = &result {
        report_start_failure(error);
    }
    result
}

/// The localized text shown when the window cannot open (no OpenGL/wgpu context, no display).
pub fn start_failure_message(error: &dyn std::fmt::Display) -> String {
    i18n::tf("App_StartFailed", &[&error.to_string()])
}

/// Says why the window could not open while the log is still being written: into the log file,
/// on standard error and, on Windows (where a windowed build has no console), in a native
/// message box, since the user would otherwise see nothing at all.
fn report_start_failure(error: &dyn std::fmt::Display) {
    let message = start_failure_message(error);
    tracing::error!("GoGoSql could not start: {error}");
    eprintln!("{message}");
    #[cfg(windows)]
    {
        let _ = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(i18n::t("App_Title"))
            .set_description(&message)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

#[cfg(test)]
mod start_failure_tests {
    /// The failure text needs no window: it is built from the localized template.
    #[test]
    fn the_start_failure_is_described() {
        let text = super::start_failure_message(&"no OpenGL context");
        assert!(text.contains("no OpenGL context"), "{text}");
        assert_ne!(text, "App_StartFailed");
    }
}
