//! Character helpers shared by the scanners. Every scanner works on byte offsets into a `&str`;
//! the characters that drive the lexical state (quotes, dashes, slashes, brackets) are ASCII, so
//! a byte offset found next to one of them is always a character boundary.

/// The character starting at byte `index`, or `None` at the end.
#[inline]
pub(crate) fn char_at(text: &str, index: usize) -> Option<char> {
    text.get(index..).and_then(|rest| rest.chars().next())
}

/// The byte at `index`, or 0 past the end.
#[inline]
pub(crate) fn byte_at(text: &str, index: usize) -> u8 {
    text.as_bytes().get(index).copied().unwrap_or(0)
}

/// The character ending right before byte `index`, or `'\0'` at the start.
#[inline]
pub(crate) fn prev_char(text: &str, index: usize) -> char {
    text.get(..index)
        .and_then(|head| head.chars().next_back())
        .unwrap_or('\0')
}

/// Byte offset of the character that ends right before `index`.
#[inline]
pub(crate) fn prev_index(text: &str, index: usize) -> usize {
    index - prev_char(text, index).len_utf8().min(index)
}

/// Advances past the character at `index`.
#[inline]
pub(crate) fn next_index(text: &str, index: usize) -> usize {
    index + char_at(text, index).map_or(1, char::len_utf8)
}

/// What a Unicode letter or digit, `_` or `$` accept as part of a name.
#[inline]
pub(crate) fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Case-insensitive ASCII comparison of `text[index..index + word.len()]` with `word`.
#[inline]
pub(crate) fn matches_ci_at(text: &str, index: usize, word: &str) -> bool {
    text.as_bytes()
        .get(index..index + word.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(word.as_bytes()))
}
