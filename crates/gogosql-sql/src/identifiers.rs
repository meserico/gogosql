//! How an engine matches identifiers: the one rule that says whether a name written in a
//! statement (or typed in a name box) is the object's current name or another one. The editors
//! use it both to decide that a save is a rename and to point their tab at the renamed object,
//! so the two can never disagree.

use crate::lex::unquote_identifier;

/// What the engine does to an identifier written without quotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnquotedFold {
    /// Kept as written.
    Keep,
    /// Folded to lower case (PostgreSQL).
    Lower,
    /// Folded to upper case (Oracle).
    Upper,
}

/// An engine's identifier matching: how it stores an unquoted identifier, and whether two
/// stored identifiers differing only in case name the same object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentifierRules {
    pub unquoted: UnquotedFold,
    pub ignore_case: bool,
}

impl IdentifierRules {
    /// Names match whatever their case (SQLite, SQL Server with its default collation, DuckDB,
    /// and engines whose rule is unknown: no case-only change is ever taken for a rename there,
    /// so nothing is dropped on a guess).
    pub const CASE_INSENSITIVE: Self = Self {
        unquoted: UnquotedFold::Keep,
        ignore_case: true,
    };
    /// Names match exactly, written as they are stored (MySQL and MariaDB on a case-sensitive
    /// file system).
    pub const EXACT: Self = Self {
        unquoted: UnquotedFold::Keep,
        ignore_case: false,
    };
    /// Quoted names match exactly, unquoted ones are folded to lower case (PostgreSQL).
    pub const FOLD_LOWER: Self = Self {
        unquoted: UnquotedFold::Lower,
        ignore_case: false,
    };
    /// Quoted names match exactly, unquoted ones are folded to upper case (Oracle).
    pub const FOLD_UPPER: Self = Self {
        unquoted: UnquotedFold::Upper,
        ignore_case: false,
    };

    /// The name the engine stores for `written`: a quoted identifier loses its quotes and keeps
    /// its case, an unquoted one is folded.
    pub fn stored(&self, written: &str) -> String {
        let written = written.trim();
        let unquoted = unquote_identifier(written);
        if unquoted != written {
            return unquoted.into_owned();
        }
        match self.unquoted {
            UnquotedFold::Keep => written.to_string(),
            UnquotedFold::Lower => written.to_lowercase(),
            UnquotedFold::Upper => written.to_uppercase(),
        }
    }

    /// The form of a stored name two names are matched by: the name itself where case matters,
    /// lower-cased where it does not, so `same(a, b)` holds exactly when the keys are equal.
    pub fn match_key<'a>(&self, stored: &'a str) -> std::borrow::Cow<'a, str> {
        let stored = stored.trim();
        if self.ignore_case {
            std::borrow::Cow::Owned(stored.to_lowercase())
        } else {
            std::borrow::Cow::Borrowed(stored)
        }
    }

    /// Whether two stored names name the same object.
    pub fn same(&self, a: &str, b: &str) -> bool {
        let (a, b) = (a.trim(), b.trim());
        if self.ignore_case {
            a == b || a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_unquoted_names_and_keeps_quoted_ones() {
        let pg = IdentifierRules::FOLD_LOWER;
        assert_eq!(pg.stored("Orders"), "orders");
        assert_eq!(pg.stored("\"Orders\""), "Orders");
        assert!(!pg.same("Orders", "orders"));
        let ora = IdentifierRules::FOLD_UPPER;
        assert_eq!(ora.stored("orders"), "ORDERS");
        assert_eq!(ora.stored("\"orders\""), "orders");
        let ci = IdentifierRules::CASE_INSENSITIVE;
        assert_eq!(ci.stored("[Orders]"), "Orders");
        assert!(ci.same("Orders", "orders"));
        assert!(!IdentifierRules::EXACT.same("Orders", "orders"));
        assert_eq!(IdentifierRules::FOLD_LOWER.match_key("Orders"), "Orders");
        assert_eq!(
            IdentifierRules::CASE_INSENSITIVE.match_key("Orders"),
            "orders"
        );
    }
}
