//! Row limit: adds `LIMIT`/`OFFSET` to queries that have none, so a large table
//! is read one page at a time.
//!
//! The clause is appended instead of wrapping the query in a subquery: a wrapper
//! rejects duplicate column names (`SELECT * FROM a JOIN b` on MySQL) and does
//! not have to keep the inner `ORDER BY`.

use crate::dialect::LexRules;
use crate::render::Format;
use crate::sql::{TokenKind, tokenize_with};

/// One page of a query that got a row limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultPage {
    /// The statement as typed, without the added clause.
    pub sql: String,
    pub format: Format,
    pub limit: u64,
    pub offset: u64,
    /// Rows in this page.
    pub rows: u64,
    /// Rows of the whole query; `None` when they could not be counted.
    pub total: Option<u64>,
    /// This page, rendered.
    pub text: String,
}

impl ResultPage {
    pub fn has_previous(&self) -> bool {
        self.offset > 0
    }

    pub fn has_next(&self) -> bool {
        match self.total {
            Some(total) => self.offset + self.rows < total,
            None => self.rows == self.limit,
        }
    }

    /// Whether the query has rows outside this page.
    pub fn is_partial(&self) -> bool {
        self.has_previous() || self.has_next()
    }

    /// `showing 200 out of 123,456 rows`, or `showing 201-400 out of ...` past
    /// the first page.
    pub fn summary(&self) -> String {
        let shown = if self.offset == 0 || self.rows == 0 {
            thousands(self.rows)
        } else {
            let first = thousands(self.offset + 1);
            format!("{first}-{}", thousands(self.offset + self.rows))
        };
        match self.total {
            Some(total) => format!("showing {shown} out of {} rows", thousands(total)),
            None => format!("showing {shown} rows"),
        }
    }
}

/// `123456` as `123,456`.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Whether a row limit can be added to `stmt` (one statement, without `;`): a
/// `SELECT`, or a `WITH` query that writes nothing, that has no `LIMIT`,
/// `OFFSET` or `FETCH` of its own and no trailing clause (`FOR UPDATE`, `INTO`)
/// that `LIMIT` cannot follow.
pub fn can_limit(stmt: &str, rules: &LexRules) -> bool {
    let mut depth = 0usize;
    let mut first = None;
    let mut writes = false;
    for token in tokenize_with(stmt, rules) {
        let text = token.text(stmt);
        match token.kind {
            TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment => continue,
            _ => {}
        }
        let word = text.to_ascii_lowercase();
        first.get_or_insert_with(|| word.clone());
        match word.as_str() {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            "insert" | "update" | "delete" | "merge" => writes = true,
            "limit" | "offset" | "fetch" | "for" | "into" | "lock" | "procedure" if depth == 0 => {
                return false;
            }
            _ => {}
        }
    }
    match first.as_deref() {
        Some("select") => true,
        Some("with") => !writes,
        _ => false,
    }
}

/// `stmt` reading `limit` rows from `offset`. The clause goes on its own line so
/// a trailing `--` comment does not swallow it.
pub fn limited(stmt: &str, limit: u64, offset: u64) -> String {
    if offset == 0 {
        format!("{stmt}\nLIMIT {limit}")
    } else {
        format!("{stmt}\nLIMIT {limit} OFFSET {offset}")
    }
}

/// Counts the rows `stmt` returns without a limit.
pub fn count_query(stmt: &str) -> String {
    format!("SELECT COUNT(*) FROM (\n{stmt}\n) AS dato_count")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::{mysql, psql, sqlite};

    #[test]
    fn limits_plain_queries() {
        for sql in [
            "select * from t",
            "  -- c\nSELECT * FROM t -- limit 1",
            "select 'limit', \"offset\" from t",
            "select * from (select * from t limit 5) as s",
            "with x as (select 1) select * from x",
            "select a from t union select a from u order by 1",
        ] {
            assert!(can_limit(sql, &sqlite::RULES), "{sql}");
        }
    }

    #[test]
    fn leaves_other_statements_alone() {
        for sql in [
            "select * from t limit 5",
            "select * from t LIMIT 5, 10",
            "select * from t offset 5",
            "select * from t fetch first 5 rows only",
            "select * from t for update",
            "select * into u from t",
            "with x as (delete from t returning *) select * from x",
            "with x as (select 1) update t set a = 1",
            "insert into t select * from u",
            "update t set a = 1",
            "explain select * from t",
            "pragma table_info(t)",
            "",
        ] {
            assert!(!can_limit(sql, &psql::RULES), "{sql}");
        }
        assert!(!can_limit(
            "select * from t lock in share mode",
            &mysql::RULES
        ));
    }

    #[test]
    fn builds_clauses() {
        assert_eq!(limited("select 1 -- c", 200, 0), "select 1 -- c\nLIMIT 200");
        assert_eq!(limited("select 1", 2, 4), "select 1\nLIMIT 2 OFFSET 4");
    }

    #[test]
    fn summaries() {
        let mut page = ResultPage {
            sql: String::new(),
            format: Format::Ascii,
            limit: 200,
            offset: 0,
            rows: 200,
            total: Some(123_456),
            text: String::new(),
        };
        assert_eq!(page.summary(), "showing 200 out of 123,456 rows");
        assert!(page.has_next() && !page.has_previous());
        page.offset = 200;
        assert_eq!(page.summary(), "showing 201-400 out of 123,456 rows");
        page.total = None;
        assert_eq!(page.summary(), "showing 201-400 rows");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }
}
