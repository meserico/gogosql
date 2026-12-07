//! The snippets menu: statement skeletons worth not typing. Their labels are SQL themselves, so
//! they read the same in every language.

/// One snippet: the label shown in the menu and the text inserted at the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snippet {
    pub label: &'static str,
    pub body: &'static str,
}

pub const SNIPPETS: &[Snippet] = &[
    Snippet {
        label: "SELECT … FROM … WHERE",
        body: "SELECT *\nFROM table_name\nWHERE condition;",
    },
    Snippet {
        label: "SELECT … JOIN",
        body: "SELECT a.*, b.*\nFROM table_a AS a\nJOIN table_b AS b ON b.id = a.b_id;",
    },
    Snippet {
        label: "SELECT … GROUP BY",
        body: "SELECT column_name, COUNT(*)\nFROM table_name\nGROUP BY column_name\nORDER BY COUNT(*) DESC;",
    },
    Snippet {
        label: "INSERT INTO … VALUES",
        body: "INSERT INTO table_name (column1, column2)\nVALUES (value1, value2);",
    },
    Snippet {
        label: "UPDATE … SET … WHERE",
        body: "UPDATE table_name\nSET column1 = value1\nWHERE condition;",
    },
    Snippet {
        label: "DELETE FROM … WHERE",
        body: "DELETE FROM table_name\nWHERE condition;",
    },
    Snippet {
        label: "CREATE TABLE",
        body: "CREATE TABLE table_name (\n    id INTEGER PRIMARY KEY,\n    name VARCHAR(100) NOT NULL\n);",
    },
    Snippet {
        label: "CREATE INDEX",
        body: "CREATE INDEX ix_table_column ON table_name (column_name);",
    },
    Snippet {
        label: "WITH … AS (CTE)",
        body: "WITH cte AS (\n    SELECT *\n    FROM table_name\n)\nSELECT *\nFROM cte;",
    },
    Snippet {
        label: "CASE WHEN … END",
        body: "CASE\n    WHEN condition THEN result\n    ELSE other_result\nEND",
    },
    Snippet {
        label: "BEGIN … COMMIT",
        body: "BEGIN;\n\n\nCOMMIT;",
    },
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_snippet_has_a_body() {
        assert!(
            super::SNIPPETS
                .iter()
                .all(|s| !s.body.trim().is_empty() && !s.label.is_empty())
        );
    }
}
