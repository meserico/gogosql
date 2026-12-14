//! File reads and writes of the result and document views, and image decoding, kept off the
//! interface thread.
//!
//! **Facade** (GoF): one place owns the rules every view follows for its files: the work runs as
//! a background task (so it shows in the Task center and a failure is reported once, with its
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

/// A failure as a coded, localized message for a view that shows it inline; I/O errors are
/// classified like every other I/O failure (the error funnel's last link).
pub fn error_text(error: &GgsError) -> String {
    use gogosql_abstractions::{CorrelationId, ExceptionTranslator};
    let detail = match error {
        GgsError::Detailed(detail) => Some((**detail).clone()),
        _ => gogosql_core::FallbackExceptionTranslator.try_translate(error, CorrelationId::new()),
    };
    let detail = detail.unwrap_or_else(|| {
        ErrorDetail::new("Error_IoFailure")
            .code("GGS-GEN-0003")
            .technical(error.to_string())
    });
    super::cards::coded_error_text(&detail)
}

/// A file system error as a coded, localized message.
pub fn io_error_text(error: std::io::Error) -> String {
    error_text(&GgsError::from(error))
}

/// Reads a whole file, refusing one larger than `limit` with a coded error. The read itself is
/// bounded: a pipe or device (whose size reads as 0) or a file growing meanwhile never makes it
/// read more than `limit + 1` bytes.
pub fn read_limited(path: &Path, limit: u64) -> GgsResult<Vec<u8>> {
    use std::io::Read;
    let too_large = || {
        GgsError::detailed(
            ErrorDetail::new("Error_FileTooLarge")
                .code("GGS-GRID-0003")
                .arg(path.display())
                .arg(limit / (1024 * 1024)),
        )
    };
    let file = std::fs::File::open(path)?;
    let hint = file.metadata().map(|m| m.len()).unwrap_or(0);
    if hint > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(hint as usize);
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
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

/// Writes a new file in `dir` named after `name` as a background task, never replacing an
/// existing one: the name is reduced to letters, digits, `-` and `_` (an empty result becomes
/// `fallback`), and a numeric suffix is added while the file exists. The file is reserved with
/// an exclusive create before it is written, so two saves never pick the same name.
pub fn spawn_write_new(
    state: &AppState,
    dir: PathBuf,
    name: String,
    fallback: &'static str,
    extension: &'static str,
    build: impl FnOnce() -> GgsResult<Vec<u8>> + Send + 'static,
) -> Pending<PathBuf> {
    let descriptor =
        BackgroundTaskDescriptor::new("Task_WritingFile").category(BackgroundTaskCategory::Export);
    state.spawn(descriptor, move |_, _| {
        write_new(&dir, &name, fallback, extension, build)
    })
}

/// The body of [`spawn_write_new`]: the reserved file is removed whenever no content lands in
/// it, the content failing to build included, so a failed save never leaves an empty file.
fn write_new(
    dir: &std::path::Path,
    name: &str,
    fallback: &str,
    extension: &str,
    build: impl FnOnce() -> GgsResult<Vec<u8>>,
) -> GgsResult<PathBuf> {
    let path = reserve_free_path(dir, name, fallback, extension)?;
    let written = build().and_then(|bytes| write_atomic(&path, &bytes).map_err(Into::into));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// File-name stem made of the letters, digits, `-` and `_` of `name`; `fallback` when nothing
/// but punctuation is left.
pub fn safe_file_stem(name: &str, fallback: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if stem.chars().all(|c| c == '_') {
        fallback.to_owned()
    } else {
        stem
    }
}

/// Creates (empty) and returns the first free `dir/<stem>[_n].<extension>`.
pub fn reserve_free_path(
    dir: &Path,
    name: &str,
    fallback: &str,
    extension: &str,
) -> GgsResult<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stem = safe_file_stem(name, fallback);
    for n in 1u32.. {
        let file = if n == 1 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}_{n}.{extension}")
        };
        let path = dir.join(file);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(GgsError::detailed(
        ErrorDetail::new("Error_IoFailure")
            .code("GGS-GEN-0003")
            .technical(format!("{}", dir.display())),
    ))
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
    // Converted in place when already RGBA8: at most the decoded buffer and the texture's.
    let rgba = reader.decode().ok()?.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_failed_build_leaves_no_reserved_file() {
        let dir = tempfile::tempdir().unwrap();
        let failed = super::write_new(dir.path(), "report", "result", "csv", || {
            Err(gogosql_abstractions::GgsError::other("failed"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let path =
            super::write_new(dir.path(), "report", "result", "csv", || Ok(b"a".to_vec())).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"a");
    }

    use super::*;

    #[test]
    fn inline_errors_carry_their_code_and_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        std::fs::write(&path, vec![0u8; 2048]).unwrap();
        let text = error_text(&read_limited(&path, 1024).unwrap_err());
        assert!(text.starts_with("GGS-GRID-0003: "), "{text}");
        assert!(!text.contains("{0}") && text.contains("big.bin"), "{text}");
    }

    #[test]
    fn new_files_never_replace_existing_ones() {
        let dir = std::env::temp_dir().join(format!("ggs-free-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = reserve_free_path(&dir, "Sales 2026", "dashboard", "json").unwrap();
        let b = reserve_free_path(&dir, "Sales/2026", "dashboard", "json").unwrap();
        assert_eq!(a, dir.join("Sales_2026.json"));
        assert_eq!(b, dir.join("Sales_2026_2.json"));
        let c = reserve_free_path(&dir, "!?/", "dashboard", "json").unwrap();
        assert_eq!(c, dir.join("dashboard.json"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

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

    #[cfg(unix)]
    #[test]
    fn a_device_reporting_no_size_is_still_bounded() {
        match read_limited(Path::new("/dev/zero"), 1024) {
            Err(GgsError::Detailed(d)) => assert_eq!(d.code.as_deref(), Some("GGS-GRID-0003")),
            other => panic!("{other:?}"),
        }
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
