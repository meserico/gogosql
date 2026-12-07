//! File reads and writes of the result and document views, and image decoding, kept off the
//! interface thread.
//!
//! **Facade** (GoF): one place owns the rules every view follows for its files: the work runs as
//! a background task (so it shows in the Task Center and a failure is reported once, with its
//! code), writes go through a temporary file renamed into place, loads are capped, and images
//! are decoded with explicit limits.

use gogosql_persistence::write_atomic;
use std::path::{Path, PathBuf};

use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ErrorDetail, GgsError, GgsResult,
};

use crate::state::AppState;
use crate::tasks::Pending;

/// The largest file "Load from file" reads into a cell.
pub const MAX_LOAD_BYTES: u64 = 256 * 1024 * 1024;

/// The largest image side the viewers decode.
pub const MAX_IMAGE_SIDE: u32 = 8192;

/// The most memory one decode may allocate.
pub const MAX_IMAGE_ALLOC: u64 = 256 * 1024 * 1024;

/// A coded, localized message for an error shown inline (not through a notification).
fn coded_text(code: &str, key: &str, technical: &str) -> String {
    let message = crate::i18n::t(key);
    if technical.is_empty() {
        format!("{code}: {message}")
    } else {
        format!("{code}: {message} ({technical})")
    }
}

/// A failure as a coded, localized message for a view that shows it inline; I/O errors are
/// classified like every other I/O failure (the error funnel's last link).
pub fn error_text(error: &GgsError) -> String {
    use gogosql_abstractions::{CorrelationId, ExceptionTranslator};
    let detail = match error {
        GgsError::Detailed(detail) => Some((**detail).clone()),
        _ => gogosql_core::FallbackExceptionTranslator.try_translate(error, CorrelationId::new()),
    };
    match detail {
        Some(d) => coded_text(
            d.code.as_deref().unwrap_or("GGS-GEN-0003"),
            &d.message_key,
            d.technical_message.as_deref().unwrap_or_default(),
        ),
        None => coded_text("GGS-GEN-0003", "Error_IoFailure", &error.to_string()),
    }
}

/// A file system error as a coded, localized message.
pub fn io_error_text(error: std::io::Error) -> String {
    error_text(&GgsError::from(error))
}

/// Reads a whole file, refusing one larger than `limit` with a coded error.
pub fn read_limited(path: &Path, limit: u64) -> GgsResult<Vec<u8>> {
    let len = std::fs::metadata(path)?.len();
    if len > limit {
        return Err(GgsError::detailed(
            ErrorDetail::new("Error_FileTooLarge")
                .code("GGS-GRID-0003")
                .arg(path.display())
                .arg(limit / (1024 * 1024)),
        ));
    }
    Ok(std::fs::read(path)?)
}

/// Writes a file as a background task; the result is the path written.
pub fn spawn_write(state: &AppState, path: PathBuf, bytes: Vec<u8>) -> Pending<PathBuf> {
    spawn_write_with(state, path, move || Ok(bytes))
}

/// Builds the bytes (an encoding, a render) and writes them, both as a background task.
pub fn spawn_write_with(
    state: &AppState,
    path: PathBuf,
    build: impl FnOnce() -> GgsResult<Vec<u8>> + Send + 'static,
) -> Pending<PathBuf> {
    let descriptor =
        BackgroundTaskDescriptor::new("Task_WritingFile").category(BackgroundTaskCategory::Export);
    state.spawn(descriptor, move |_, _| {
        write_atomic(&path, &build()?)?;
        Ok(path)
    })
}

/// Encodes RGBA pixels as PNG.
pub fn encode_png(width: u32, height: u32, rgba: Vec<u8>) -> GgsResult<Vec<u8>> {
    let encode_error = |technical: String| {
        GgsError::detailed(
            ErrorDetail::new("Error_ImageEncode")
                .code("GGS-GRID-0004")
                .technical(technical),
        )
    };
    let image = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| encode_error(format!("{width}×{height}")))?;
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| encode_error(e.to_string()))?;
    Ok(png)
}

/// Reads a file of at most `limit` bytes as a background task.
pub fn spawn_read(state: &AppState, path: PathBuf, limit: u64) -> Pending<Vec<u8>> {
    let descriptor =
        BackgroundTaskDescriptor::new("Task_ReadingFile").category(BackgroundTaskCategory::Import);
    state.spawn(descriptor, move |_, _| read_limited(&path, limit))
}

/// Decodes an image with bounded dimensions and allocation; `None` when the bytes are not an
/// image or the image is too large.
pub fn decode_image(bytes: &[u8]) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_through_a_temporary_file_and_caps_reads() {
        let dir = std::env::temp_dir().join(format!("ggs-file-io-{}", std::process::id()));
        let path = dir.join("a.bin");
        write_atomic(&path, b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        assert!(!dir.join("a.bin.tmp").exists());
        assert_eq!(read_limited(&path, 5).unwrap(), b"hello");
        match read_limited(&path, 4) {
            Err(GgsError::Detailed(d)) => assert_eq!(d.code.as_deref(), Some("GGS-GRID-0003")),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn decodes_small_images_and_refuses_huge_ones() {
        let mut png = Vec::new();
        image::RgbaImage::new(2, 3)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(decode_image(&png).unwrap().resolution(), [2, 3]);
        let mut huge = Vec::new();
        image::GrayImage::new(MAX_IMAGE_SIDE + 1, 1)
            .write_to(
                &mut std::io::Cursor::new(&mut huge),
                image::ImageFormat::Png,
            )
            .unwrap();
        assert!(decode_image(&huge).is_none());
        assert!(decode_image(b"not an image").is_none());
    }
}
