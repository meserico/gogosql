//! Name patterns with `*` and `?` wildcards, case ignored: the explorer's hidden objects and the
//! schema compare's exclusions share this one matcher. A pattern is compiled once (lower-cased,
//! split into characters); matching is the iterative two-pointer glob with a single star
//! backtrack, linear in practice and never exponential, and allocates nothing for ASCII names.

/// A compiled name pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamePattern {
    chars: Vec<char>,
}

impl NamePattern {
    /// The whole name must match `pattern`.
    pub fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().flat_map(char::to_lowercase).collect(),
        }
    }

    /// Like [`NamePattern::new`], but a pattern without wildcards matches anywhere in the name
    /// (`tmp` finds `my_tmp_table`).
    pub fn contains_when_plain(pattern: &str) -> Self {
        if pattern.contains(['*', '?']) {
            Self::new(pattern)
        } else {
            Self::new(&format!("*{pattern}*"))
        }
    }

    /// Patterns separated by commas or semicolons, blanks skipped.
    pub fn list(text: &str, make: fn(&str) -> Self) -> Vec<Self> {
        text.split([',', ';'])
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(make)
            .collect()
    }

    /// Whether `name` matches, case ignored.
    pub fn matches(&self, name: &str) -> bool {
        if name.is_ascii() {
            glob(&self.chars, name.len(), |i| {
                char::from(name.as_bytes()[i].to_ascii_lowercase())
            })
        } else {
            let text: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
            glob(&self.chars, text.len(), |i| text[i])
        }
    }
}

/// Iterative glob: on a mismatch, go back to just after the last `*` and let it eat one more
/// character. Each text position is retried at most once per star, so no blow-up.
fn glob(p: &[char], len: usize, at: impl Fn(usize) -> char) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < len {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || c == at(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::NamePattern;

    #[test]
    fn matches_wildcards_case_ignored() {
        let p = NamePattern::new("TMP_*");
        assert!(p.matches("tmp_orders"));
        assert!(!p.matches("my_tmp"));
        assert!(NamePattern::new("a?c").matches("ABC"));
        assert!(!NamePattern::new("a?c").matches("ac"));
        assert!(NamePattern::new("*_old").matches("Orders_OLD"));
        assert!(NamePattern::new("*").matches(""));
        assert!(NamePattern::new("ÄB*").matches("äbc"));
        assert!(!NamePattern::new("abc").matches("xabcx"));
        assert!(NamePattern::contains_when_plain("abc").matches("xABCx"));
    }

    #[test]
    fn a_pathological_pattern_stays_fast() {
        let name = "a".repeat(5000);
        let p = NamePattern::new("*a*a*a*a*a*a*a*a*b");
        let start = std::time::Instant::now();
        assert!(!p.matches(&name));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn splits_a_list() {
        let list = NamePattern::list(" a*, ;b ", NamePattern::new);
        assert_eq!(list.len(), 2);
    }
}
