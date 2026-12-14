//! The character encodings of the text formats (delimited and fixed-width): one place that
//! decides how bytes become text on import and text becomes bytes on export. Decoding is strict:
//! a byte sequence that is not valid in the chosen encoding fails the read with a coded error
//! naming the line, instead of turning letters into replacement characters the import then
//! stores. Encoding is strict too: a character the chosen encoding cannot hold fails the export.

use crate::format::Input;
use gogosql_abstractions::{ErrorDetail, FormatOptions, GgsError, GgsResult};
use std::io::Read;

/// The option every text format uses for its encoding.
pub const ENCODING_SETTING: &str = "Encoding";
/// The encodings offered, as stored in the options.
pub const ENCODING_CHOICES: &[&str] = &["utf-8", "utf-8-bom", "latin1"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// UTF-8 with a byte order mark written first (read the same as UTF-8).
    Utf8Bom,
    /// ISO-8859-1: one byte per character, U+0000 to U+00FF.
    Latin1,
}

impl Encoding {
    pub fn of(options: &FormatOptions) -> Self {
        match options.text(ENCODING_SETTING, "utf-8").as_str() {
            "utf-8-bom" => Self::Utf8Bom,
            "latin1" => Self::Latin1,
            _ => Self::Utf8,
        }
    }

    /// A stream of UTF-8 bytes read from `input`: a byte order mark is skipped (and announces
    /// UTF-8 whatever was chosen); Latin-1 bytes are turned into UTF-8 as they are read. UTF-8
    /// input passes through unchanged and is checked by [`decode`].
    pub fn reader(self, mut input: Input) -> std::io::Result<Box<dyn Read + Send>> {
        let mut head = [0u8; 3];
        let mut got = 0;
        while got < 3 {
            let n = input.read(&mut head[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 3 && head == [0xEF, 0xBB, 0xBF] {
            return Ok(Box::new(input));
        }
        let rest = std::io::Cursor::new(head[..got].to_vec()).chain(input);
        Ok(match self {
            Self::Latin1 => Box::new(Latin1Reader::new(rest)),
            Self::Utf8 | Self::Utf8Bom => Box::new(rest),
        })
    }

    /// The byte order mark written before the first byte, if any.
    pub fn preamble(self) -> &'static [u8] {
        match self {
            Self::Utf8Bom => &[0xEF, 0xBB, 0xBF],
            Self::Utf8 | Self::Latin1 => &[],
        }
    }

    /// Appends `text` in this encoding to `out`. A character Latin-1 cannot hold fails with a
    /// coded error: writing `?` in its place would lose the value without a word.
    pub fn encode_into(self, text: &str, out: &mut Vec<u8>) -> GgsResult<()> {
        match self {
            Self::Utf8 | Self::Utf8Bom => out.extend_from_slice(text.as_bytes()),
            Self::Latin1 => {
                out.reserve(text.len());
                for c in text.chars() {
                    let code = c as u32;
                    if code > 0xFF {
                        return Err(GgsError::detailed(
                            ErrorDetail::new("Error_NotLatin1")
                                .code("GGS-TRF-0004")
                                .arg(c)
                                .technical(format!("U+{code:04X} cannot be written in Latin-1.")),
                        ));
                    }
                    out.push(code as u8);
                }
            }
        }
        Ok(())
    }
}

/// Where in a file a piece of text was read, named by a decoding error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAt {
    /// The 1-based line of a text format, which has an encoding setting to change.
    Line(u64),
    /// The byte offset of a value in a document format that is UTF-8 by definition.
    Byte(u64),
    /// The 1-based row of a binary format (Parquet) whose text is UTF-8 by definition.
    Row(u64),
}

/// The one rule every importer decodes text with: `bytes` must be UTF-8, or the read fails with
/// GGS-TRF-0003 naming where the bad bytes are. Nothing is ever replaced with U+FFFD: an import
/// that "succeeds" with every accented letter lost is worse than one that stops. A text format's
/// error adds the advice to choose the Latin-1 encoding, which reads any byte.
pub fn decode(bytes: &[u8], at: TextAt) -> GgsResult<&str> {
    std::str::from_utf8(bytes).map_err(|e| {
        let (key, place, number) = match at {
            TextAt::Line(n) => ("Error_FileNotUtf8", "Line", n),
            TextAt::Byte(n) => ("Error_FileNotUtf8AtByte", "Byte", n),
            TextAt::Row(n) => ("Error_FileNotUtf8AtRow", "Row", n),
        };
        let mut detail = ErrorDetail::new(key)
            .code("GGS-TRF-0003")
            .arg(number)
            .technical(format!("{place} {number} is not valid UTF-8: {e}"));
        if matches!(at, TextAt::Line(_)) {
            detail = detail.remediation("Remediation_ChooseLatin1");
        }
        GgsError::detailed(detail)
    })
}

/// [`decode`] into an owned string.
pub fn decode_owned(bytes: &[u8], at: TextAt) -> GgsResult<String> {
    decode(bytes, at).map(str::to_owned)
}

/// Turns Latin-1 bytes into UTF-8 as they are read, so a parser only ever sees UTF-8.
struct Latin1Reader<R> {
    inner: R,
    pending: Option<u8>,
    /// The raw bytes of one read, kept between reads so none allocates.
    raw: Vec<u8>,
}

impl<R> Latin1Reader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            pending: None,
            raw: Vec::new(),
        }
    }
}

impl<R: Read> Read for Latin1Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut written = 0;
        if let Some(b) = self.pending.take() {
            buf[0] = b;
            written = 1;
        }
        // Each input byte becomes at most two output bytes.
        let room = (buf.len() - written) / 2;
        if room == 0 {
            if written > 0 {
                return Ok(written);
            }
            // A one-byte buffer: read a single byte and keep the second half of its encoding.
            let mut one = [0u8; 1];
            if self.inner.read(&mut one)? == 0 {
                return Ok(0);
            }
            let b = one[0];
            if b < 0x80 {
                buf[0] = b;
            } else {
                buf[0] = 0xC0 | (b >> 6);
                self.pending = Some(0x80 | (b & 0x3F));
            }
            return Ok(1);
        }
        if self.raw.len() < room {
            self.raw.resize(room, 0);
        }
        let n = self.inner.read(&mut self.raw[..room])?;
        for &b in &self.raw[..n] {
            if b < 0x80 {
                buf[written] = b;
                written += 1;
            } else {
                buf[written] = 0xC0 | (b >> 6);
                buf[written + 1] = 0x80 | (b & 0x3F);
                written += 2;
            }
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin1_reads_every_byte_and_utf8_refuses_invalid_bytes() {
        let bytes = b"citt\xe0;\x80\n".to_vec();
        let mut text = String::new();
        Encoding::Latin1
            .reader(Box::new(std::io::Cursor::new(bytes.clone())))
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "citt\u{e0};\u{80}\n");
        let error = decode(&bytes, TextAt::Line(3)).unwrap_err();
        assert!(
            matches!(&error, GgsError::Detailed(d) if d.code.as_deref() == Some("GGS-TRF-0003")
                && d.message_arguments == ["3"]),
            "{error:?}"
        );
    }

    #[test]
    fn latin1_refuses_what_it_cannot_hold() {
        let mut out = Vec::new();
        Encoding::Latin1.encode_into("città", &mut out).unwrap();
        assert_eq!(out, b"citt\xe0");
        let error = Encoding::Latin1.encode_into("€", &mut out).unwrap_err();
        assert!(
            matches!(error, GgsError::Detailed(d) if d.code.as_deref() == Some("GGS-TRF-0004"))
        );
    }

    #[test]
    fn latin1_reader_works_with_one_byte_buffers() {
        let mut reader = Latin1Reader::new(&b"a\xE9b"[..]);
        let mut out = Vec::new();
        let mut buf = [0u8; 1];
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(String::from_utf8(out).unwrap(), "aéb");
    }
}
