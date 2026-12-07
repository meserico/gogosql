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

/// The closing quote of an identifier opened by `text`'s first byte, if it is quoted.
fn closing_quote(text: &str) -> Option<char> {
    match text.as_bytes().first() {
        Some(b'"') => Some('"'),
        Some(b'`') => Some('`'),
        Some(b'[') => Some(']'),
        _ => None,
    }
}

/// The text between an identifier's quotes (`"x"`, `` `x` ``, `[x]`), doubled quotes left as
/// written. Text that is not quoted is returned as it is; an identifier still being typed
/// (`"città`, no closing quote) loses only its opening quote. The quotes are ASCII, so every
/// slice stays on a character boundary.
pub(crate) fn identifier_body(text: &str) -> &str {
    let Some(close) = closing_quote(text) else {
        return text;
    };
    let rest = &text[1..];
    rest.strip_suffix(close).unwrap_or(rest)
}

/// The name a quoted identifier stands for: [`identifier_body`] with a doubled closing quote
/// inside (`""`, ` `` `, `]]`) read as one.
///
/// The one place that owns the rule for every reader in the crate.
pub fn unquote_identifier(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let body = identifier_body(text);
    let doubled = match closing_quote(text) {
        Some('"') => "\"\"",
        Some('`') => "``",
        Some(_) => "]]",
        None => return Cow::Borrowed(body),
    };
    if body.contains(doubled) {
        Cow::Owned(body.replace(doubled, &doubled[..1]))
    } else {
        Cow::Borrowed(body)
    }
}

#[cfg(test)]
mod unquote_tests {
    use super::unquote_identifier as u;

    #[test]
    fn unquotes_every_style_and_undoubles() {
        assert_eq!(u("\"a\"\"b\""), "a\"b");
        assert_eq!(u("`a``b`"), "a`b");
        assert_eq!(u("[a]]b]"), "a]b");
        assert_eq!(u("plain"), "plain");
        assert_eq!(u("\""), "");
        assert_eq!(u(""), "");
    }

    #[test]
    fn unterminated_multibyte_names_do_not_panic() {
        assert_eq!(u("\"città"), "città");
        assert_eq!(u("[perché"), "perché");
        assert_eq!(u("`è"), "è");
    }
}
