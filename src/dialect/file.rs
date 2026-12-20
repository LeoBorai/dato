//! File dialect: lexical rules and keywords of the static file query engine.

use super::LexRules;

pub const RULES: LexRules = LexRules {
    double_quote_is_string: false,
    bracket_idents: false,
    backslash_escapes: false,
    hash_comments: false,
    dash_comment_needs_space: false,
    trigger_bodies: false,
    dollar_quotes: false,
    nested_block_comments: false,
    escape_strings: false,
};

/// First words of statements that can change the visible schema: `CREATE TABLE
/// ... AS` registers a new in-memory table.
pub const SCHEMA_CHANGES: &[&str] = &["create"];

/// Words the file engine reads as keywords, sorted for binary search.
pub const KEYWORDS: &[&str] = &[
    "ALL",
    "AND",
    "AS",
    "ASC",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CREATE",
    "CROSS",
    "DESC",
    "DISTINCT",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IN",
    "INNER",
    "INTERSECT",
    "IS",
    "JOIN",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "RIGHT",
    "SELECT",
    "TABLE",
    "THEN",
    "TRUE",
    "UNION",
    "USING",
    "WHEN",
    "WHERE",
    "WITH",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_are_sorted() {
        assert!(KEYWORDS.windows(2).all(|w| w[0] < w[1]));
    }
}
