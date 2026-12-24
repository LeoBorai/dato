//! `\refresh`: repeats a `SELECT` on a fixed interval.

use std::time::Duration;

use crate::dialect::{Dialect, LexRules};
use crate::safeguard::is_guarded;
use crate::server::Server;
use crate::sql::{TokenKind, split_statements_with, tokenize_with};

/// The shortest interval allowed.
pub const MIN_INTERVAL: Duration = Duration::from_secs(1);

pub const USAGE: &str = "usage: \\refresh <interval>, for example \\refresh 1s or \\refresh 5m";

/// Parses `1s`, `30s`, `5m` or `2h`. Fails below one second.
pub fn parse_interval(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .filter(|&i| i > 0)
        .ok_or_else(|| USAGE.to_string())?;
    let (digits, unit) = text.split_at(split);
    let n: u64 = digits.parse().map_err(|_| USAGE.to_string())?;
    let secs = match unit {
        "s" => Some(n),
        "m" => n.checked_mul(60),
        "h" => n.checked_mul(3600),
        _ => return Err(USAGE.to_string()),
    }
    .ok_or("interval is too large")?;
    let interval = Duration::from_secs(secs);
    if interval < MIN_INTERVAL {
        return Err("the minimum interval is 1s".into());
    }
    Ok(interval)
}

/// Whether `sql` is exactly one plain `SELECT`: nothing that writes
/// (`UPDATE`, `DELETE`), creates a table (`INTO`) or locks rows (`FOR`).
pub fn is_select_only(sql: &str, rules: &LexRules) -> bool {
    let statements = split_statements_with(sql, rules);
    let [statement] = statements.as_slice() else {
        return false;
    };
    let words: Vec<String> = tokenize_with(statement, rules)
        .into_iter()
        .filter(|t| t.kind == TokenKind::Word)
        .map(|t| t.text(statement).to_ascii_lowercase())
        .collect();
    words.first().is_some_and(|w| w == "select")
        && !words.iter().any(|w| w == "into" || w == "for")
        && !is_guarded(statement, rules)
}

/// Whether `stmt` is one MongoDB `find` or `findOne` whose cursor methods only
/// shape the read (`sort`, `limit`, `skip`, `projection`).
pub fn is_find_only(stmt: &str) -> bool {
    use crate::client::mongodb::shell::{Statement, parse};
    let stmt = stmt.trim().trim_end_matches(';');
    let Ok(Statement::Call(call)) = parse(stmt) else {
        return false;
    };
    call.collection.is_some()
        && matches!(call.method.as_str(), "find" | "findOne")
        && call.chain.iter().all(|(name, _)| {
            matches!(
                name.as_str(),
                "sort" | "limit" | "skip" | "projection" | "project" | "pretty" | "toArray"
            )
        })
}

/// Whether `\\refresh` may repeat `sql` on this server.
pub fn is_refreshable(sql: &str, server: Server) -> bool {
    match server {
        Server::MongoDb => is_find_only(sql),
        _ => is_select_only(sql, &server.lex_rules()),
    }
}

/// `1.5s` style text for warnings.
pub fn show(d: Duration) -> String {
    format!("{:.1}s", d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::sqlite;

    #[test]
    fn parses_intervals() {
        assert_eq!(parse_interval("1s"), Ok(Duration::from_secs(1)));
        assert_eq!(parse_interval("5m"), Ok(Duration::from_secs(300)));
        assert_eq!(parse_interval(" 2h "), Ok(Duration::from_secs(7200)));
        for bad in ["", "s", "5", "5x", "-1s", "1.5s", "0s", "0m", "1 s"] {
            assert!(parse_interval(bad).is_err(), "{bad}");
        }
        assert!(parse_interval("99999999999999999999h").is_err());
        assert!(parse_interval(&format!("{}h", u64::MAX)).is_err());
    }

    #[test]
    fn only_finds() {
        for ok in [
            "db.users.find({age: {$gt: 30}}).sort({age: -1}).limit(5)",
            "db.users.find()",
            "db.users.findOne({a: 1});",
        ] {
            assert!(is_find_only(ok), "{ok}");
            assert!(is_refreshable(ok, Server::MongoDb), "{ok}");
        }
        for bad in [
            "db.users.deleteMany({})",
            "db.users.updateOne({}, {$set: {a: 1}})",
            "db.users.aggregate([{$out: 'x'}])",
            "db.users.insertOne({a: 1})",
            "db.users.find().forEach(x)",
            "db.getName()",
            "show dbs",
            "select 1",
            "",
        ] {
            assert!(!is_find_only(bad), "{bad}");
        }
        assert!(!is_refreshable("db.users.find()", Server::Sqlite));
        assert!(is_refreshable("select 1", Server::Sqlite));
    }

    #[test]
    fn only_selects() {
        let r = &sqlite::RULES;
        for ok in [
            "select 1",
            "  -- c\nSELECT * from t;",
            "select 'delete' from t",
        ] {
            assert!(is_select_only(ok, r), "{ok}");
        }
        for bad in [
            "delete from t",
            "update t set a = 1",
            "select 1; delete from t",
            "select 1; select 2",
            "select * into x from t",
            "select * from t for update",
            "with x as (select 1) select * from x",
            "insert into t values (1)",
            "",
        ] {
            assert!(!is_select_only(bad, r), "{bad}");
        }
    }
}
