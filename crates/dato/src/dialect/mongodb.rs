//! MongoDB dialect: statements are shell calls (`db.users.find({...})`), so
//! the lexical rules follow JavaScript strings and the keywords are shell words.

use super::LexRules;

pub const RULES: LexRules = LexRules {
    double_quote_is_string: true,
    bracket_idents: false,
    backslash_escapes: true,
    hash_comments: false,
    dash_comment_needs_space: false,
    trigger_bodies: false,
    dollar_quotes: false,
    nested_block_comments: false,
    escape_strings: false,
};

/// Calls that can add or remove a collection (inserts create one implicitly).
const SCHEMA_CALLS: &[&str] = &[
    "createCollection(",
    "dropDatabase(",
    ".drop(",
    ".insertOne(",
    ".insertMany(",
];

/// Whether a statement can change the visible databases or collections: `use`
/// switches database, some calls create or drop collections.
pub fn changes_schema(stmt: &str) -> bool {
    let stmt = stmt.trim_start();
    let is_use = stmt
        .split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("use"));
    is_use || SCHEMA_CALLS.iter().any(|c| stmt.contains(c))
}

/// Words of the shell syntax, sorted for binary search.
pub const KEYWORDS: &[&str] = &[
    "COLLECTIONS",
    "DATABASES",
    "DB",
    "DBS",
    "FALSE",
    "NEW",
    "NULL",
    "SHOW",
    "TRUE",
    "USE",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_are_sorted() {
        assert!(KEYWORDS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn schema_changes() {
        assert!(changes_schema("use app"));
        assert!(changes_schema("db.t.insertOne({a: 1})"));
        assert!(changes_schema("db.t.drop()"));
        assert!(!changes_schema("db.t.find({})"));
        assert!(!changes_schema("show dbs"));
    }
}
