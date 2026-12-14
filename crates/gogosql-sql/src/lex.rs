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

/// The one rule for a character of a name: an ASCII letter or digit, `_`, `$`, or any character
/// outside ASCII that is not whitespace. PostgreSQL's and MySQL's scanners take every byte past
/// ASCII as a name character (`x€$a$` is one name, not `x€` and a dollar-quoted body), so the
/// lexer must too, or a fail-closed check could read a name as the start of a string.
#[inline]
pub(crate) fn is_identifier_char(c: char) -> bool {
    is_tag_char(c) || c == '$'
}

/// A character of a `$tag$` (a name character without `$`).
#[inline]
pub(crate) fn is_tag_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && !c.is_whitespace())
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
    if strip_unicode_prefix(text).is_some() {
        return Some('"');
    }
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
    let rest = strip_unicode_prefix(text).unwrap_or(&text[1..]);
    rest.strip_suffix(close).unwrap_or(rest)
}

/// The body after `U&"` of a Unicode-escaped identifier (PostgreSQL, DuckDB).
fn strip_unicode_prefix(text: &str) -> Option<&str> {
    let b = text.as_bytes();
    (b.len() >= 3 && matches!(b[0], b'U' | b'u') && b[1] == b'&' && b[2] == b'"')
        .then(|| &text[3..])
}

/// Decodes `\XXXX`, `\+XXXXXX` and `\\` (the default escape of `U&` text). An escape that does
/// not decode is kept as written, which names nothing the readers know.
fn decode_unicode_escapes(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('\\') {
            out.push('\\');
            rest = tail;
            continue;
        }
        let (digits, skip) = match after.strip_prefix('+') {
            Some(six) => (six.get(..6), 7),
            None => (after.get(..4), 4),
        };
        match digits
            // `from_str_radix` takes a sign too; the escape is hex digits only.
            .filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|d| u32::from_str_radix(d, 16).ok())
            .and_then(char::from_u32)
        {
            Some(c) => {
                out.push(c);
                rest = &after[skip..];
            }
            None => {
                out.push('\\');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The name a quoted identifier stands for: [`identifier_body`] with a doubled closing quote
/// inside (`""`, ` `` `, `]]`) read as one.
///
/// The one place that owns the rule for every reader in the crate.
pub fn unquote_identifier(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let body = identifier_body(text);
    if strip_unicode_prefix(text).is_some() {
        return Cow::Owned(decode_unicode_escapes(&body.replace("\"\"", "\"")));
    }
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

/// The value of a string literal under the dialect's rules: doubled quotes, backslash escapes
/// where the dialect (or PostgreSQL's `E'…'`) has them, MySQL's `"…"` strings. `None` for a
/// literal that is not plain text.
pub(crate) fn decode_literal(
    text: &str,
    options: &gogosql_abstractions::SplitterOptions,
) -> Option<String> {
    let start = text.find(['\'', '"'])?;
    let prefix = &text[..start];
    let escape_prefix = options.supports_escape_string_prefix && prefix.eq_ignore_ascii_case("E");
    if !(prefix.is_empty() || prefix.eq_ignore_ascii_case("N") || escape_prefix) {
        return None;
    }
    let quote = text[start..].chars().next()?;
    let body = &text[start..];
    if body.len() < 2 || !body.ends_with(quote) {
        return None;
    }
    let body = &body[1..body.len() - 1];
    let backslashes = options.supports_backslash_escapes || escape_prefix;
    let mut value = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c == quote {
            // A doubled quote stands for one.
            chars.next();
            value.push(quote);
        } else if c == '\\' && backslashes {
            match chars.next()? {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                'b' => value.push('\u{8}'),
                // MySQL keeps the backslash before a LIKE wildcard: `\%` is `\%` in the value.
                e @ ('%' | '_') if options.supports_backslash_escapes => {
                    value.push('\\');
                    value.push(e);
                }
                // Numeric and Unicode escapes are not read back: the text says what it is.
                '0'..='9' | 'x' | 'u' | 'U' | 'Z' | 'f' => return None,
                other => value.push(other),
            }
        } else {
            value.push(c);
        }
    }
    Some(value)
}

#[cfg(test)]
mod unquote_tests {
    use super::unquote_identifier as u;

    /// Audit cycle 32: a sign is not a hex digit of a Unicode escape.
    #[test]
    fn a_signed_unicode_escape_is_kept_as_written() {
        assert_eq!(u("U&\"\\++00041\""), "\\++00041");
        assert_eq!(u("U&\"\\+000041\""), "A");
    }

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
    fn unicode_escaped_names_are_decoded() {
        assert_eq!(
            u("U&\"default_\\0074ransaction_read\\005fonly\""),
            "default_transaction_read_only"
        );
        assert_eq!(u("u&\"a\\+000062\\\\\""), "ab\\");
        assert_eq!(u("U&\"bad\\zz\""), "bad\\zz");
    }

    #[test]
    fn unterminated_multibyte_names_do_not_panic() {
        assert_eq!(u("\"città"), "città");
        assert_eq!(u("[perché"), "perché");
        assert_eq!(u("`è"), "è");
    }
}
