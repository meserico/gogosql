//! Reading script files: the one text-decoding rule of every script read from disk (the
//! editor, "Run SQL file", restores and scheduled scripts), and the size limit the editor can
//! bear (writes go through
//! [`gogosql_persistence::write_atomic`]). Both run on background tasks (see
//! `GoGoSqlApp::open_script` and `GoGoSqlApp::write_editor`), never on the UI thread.

use crate::i18n::tf;
use std::path::Path;

/// The largest script the editor opens: the editor keeps the whole text in memory and lays it
/// out every frame, so a multi-gigabyte dump would freeze the UI.
pub const MAX_SCRIPT_BYTES: u64 = 32 * 1024 * 1024;

/// Reads a script, refusing one too large for the editor.
pub fn read_script(path: &Path) -> std::io::Result<String> {
    let size = std::fs::metadata(path)?.len();
    if size > MAX_SCRIPT_BYTES {
        return Err(std::io::Error::other(tf(
            "File_TooLarge",
            &[&(size / (1024 * 1024)), &(MAX_SCRIPT_BYTES / (1024 * 1024))],
        )));
    }
    let bytes = std::fs::read(path)?;
    let mut text = String::with_capacity(bytes.len());
    let mut decoder = ScriptDecoder::default();
    decoder.push(&bytes, &mut text)?;
    decoder.finish(&mut text, false)?;
    Ok(text)
}

/// The encoding a script is written in, told by its byte-order mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

/// Decodes a script given a piece at a time (**Iterator**-friendly: a stream never holds more
/// than a partial character back). A UTF-8 byte-order mark is dropped, a UTF-16 one switches
/// to UTF-16, and anything else must be valid UTF-8: an invalid byte is refused with
/// GGS-SCR-0001 naming its offset, never replaced, so a Latin-1 dump is not run with
/// replacement characters written into the data.
#[derive(Debug, Default)]
pub struct ScriptDecoder {
    encoding: Option<Encoding>,
    /// Bytes of a character not complete yet.
    held: Vec<u8>,
    /// Offset in the file of `held`'s first byte.
    offset: u64,
}

impl ScriptDecoder {
    /// Bytes read but not decoded yet (at most a partial character, or a mark being read).
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Decodes `bytes` onto `out`, holding back a character cut at the end.
    pub fn push(&mut self, bytes: &[u8], out: &mut String) -> std::io::Result<()> {
        self.held.extend_from_slice(bytes);
        if self.encoding.is_none() {
            // Wait for enough bytes to tell a mark from text.
            if self.held.len() < 3
                && [&[0xEF, 0xBB, 0xBF][..], &[0xFF, 0xFE], &[0xFE, 0xFF]]
                    .iter()
                    .any(|mark| mark.starts_with(&self.held))
            {
                return Ok(());
            }
            self.detect();
        }
        self.decode(out)
    }

    /// Ends the text. With `truncated` (a preview cut at a byte limit) a character cut at the
    /// end is dropped; otherwise it is an error.
    pub fn finish(&mut self, out: &mut String, truncated: bool) -> std::io::Result<()> {
        if self.encoding.is_none() {
            self.detect();
            self.decode(out)?;
        }
        if self.held.is_empty() || truncated {
            self.held.clear();
            return Ok(());
        }
        Err(invalid(self.offset))
    }

    fn detect(&mut self) {
        let (encoding, mark) = match self.held.as_slice() {
            [0xEF, 0xBB, 0xBF, ..] => (Encoding::Utf8, 3),
            [0xFF, 0xFE, ..] => (Encoding::Utf16Le, 2),
            [0xFE, 0xFF, ..] => (Encoding::Utf16Be, 2),
            _ => (Encoding::Utf8, 0),
        };
        self.held.drain(..mark);
        self.offset += mark as u64;
        self.encoding = Some(encoding);
    }

    fn decode(&mut self, out: &mut String) -> std::io::Result<()> {
        let used = match self.encoding.unwrap_or(Encoding::Utf8) {
            Encoding::Utf8 => match std::str::from_utf8(&self.held) {
                Ok(text) => {
                    out.push_str(text);
                    self.held.len()
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if e.error_len().is_some() {
                        return Err(invalid(self.offset + valid as u64));
                    }
                    // Valid by the check above.
                    out.push_str(std::str::from_utf8(&self.held[..valid]).unwrap_or_default());
                    valid
                }
            },
            encoding => {
                let unit = |pair: &[u8; 2]| match encoding {
                    Encoding::Utf16Le => u16::from_le_bytes(*pair),
                    _ => u16::from_be_bytes(*pair),
                };
                let mut units: Vec<u16> = self.held.as_chunks::<2>().0.iter().map(unit).collect();
                // A surrogate pair cut at the end waits for its second half.
                if units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                    units.pop();
                }
                let mut at = self.offset;
                for c in char::decode_utf16(units.iter().copied()) {
                    match c {
                        Ok(c) => {
                            at += 2 * c.len_utf16() as u64;
                            out.push(c);
                        }
                        Err(_) => return Err(invalid(at)),
                    }
                }
                units.len() * 2
            }
        };
        self.held.drain(..used);
        self.offset += used as u64;
        Ok(())
    }
}

/// GGS-SCR-0001: the script is not valid text at `offset`.
fn invalid(offset: u64) -> std::io::Error {
    let error = gogosql_abstractions::GgsError::detailed(
        gogosql_abstractions::ErrorDetail::new("Script_NotText")
            .code("GGS-SCR-0001")
            .arg(offset.to_string()),
    );
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        crate::results::file_io::error_text(&error),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_large_scripts_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.sql");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_SCRIPT_BYTES + 1).unwrap();
        assert!(read_script(&path).is_err());
    }

    fn decoded(bytes: &[u8], piece: usize) -> std::io::Result<String> {
        let mut out = String::new();
        let mut d = ScriptDecoder::default();
        for chunk in bytes.chunks(piece) {
            d.push(chunk, &mut out)?;
        }
        d.finish(&mut out, false)?;
        Ok(out)
    }

    #[test]
    fn a_utf8_mark_is_dropped_and_cut_characters_wait_for_their_end() {
        let text = "\u{FEFF}SELECT 'è€😀';".as_bytes();
        for piece in 1..5 {
            assert_eq!(decoded(text, piece).unwrap(), "SELECT 'è€😀';");
        }
    }

    #[test]
    fn utf16_scripts_are_decoded() {
        let mut le = vec![0xFF, 0xFE];
        let mut be = vec![0xFE, 0xFF];
        for u in "SELECT '😀';".encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
            be.extend_from_slice(&u.to_be_bytes());
        }
        for piece in 1..4 {
            assert_eq!(decoded(&le, piece).unwrap(), "SELECT '😀';");
            assert_eq!(decoded(&be, piece).unwrap(), "SELECT '😀';");
        }
    }

    #[test]
    fn latin1_is_refused_with_the_offset() {
        let error = decoded(b"SELECT 'caf\xE9';", 4).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("GGS-SCR-0001"), "{error}");
        assert!(error.to_string().contains("11"), "{error}");
    }

    #[test]
    fn a_cut_preview_drops_its_last_partial_character() {
        let mut out = String::new();
        let mut d = ScriptDecoder::default();
        d.push(&"aè".as_bytes()[..2], &mut out).unwrap();
        assert!(d.finish(&mut out.clone(), false).is_err());
        d.finish(&mut out, true).unwrap();
        assert_eq!(out, "a");
    }
}
