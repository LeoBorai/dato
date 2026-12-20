//! SQL dumps: splitting them into statements and running those in order.

use super::{Cancel, ImportError, Progress};
use crate::client::Client;
use crate::dialect::Dialect;
use crate::server::Server;
use crate::sql::{TokenKind, split_statements_with, tokenize_with};

pub struct Dump {
    sql: String,
}

/// Blanks the `\restrict` lines recent `pg_dump` versions write. Other client
/// commands, inline `COPY` data and `DELIMITER` need `psql` or `mysql`.
fn clean(server: Server, text: &str) -> Result<String, ImportError> {
    let rules = server.lex_rules();
    let invalid = |m: &str| Err(ImportError::Invalid(m.to_string()));
    let mut sql = String::with_capacity(text.len());
    let mut copied = 0;
    // First words of the current statement.
    let mut words: Vec<String> = Vec::new();
    let mut from_stdin = false;
    for t in tokenize_with(text, &rules) {
        if t.start < copied {
            continue;
        }
        let at_line_start = || {
            text[..t.start]
                .rsplit('\n')
                .next()
                .is_some_and(|l| l.trim().is_empty())
        };
        match t.kind {
            TokenKind::Punct if t.text(text) == ";" => {
                words.clear();
                from_stdin = false;
            }
            TokenKind::Punct if t.text(text) == "\\" && words.is_empty() && at_line_start() => {
                let end = text[t.start..]
                    .find('\n')
                    .map_or(text.len(), |p| t.start + p);
                let line = &text[t.start..end];
                if !line.starts_with("\\restrict") && !line.starts_with("\\unrestrict") {
                    return invalid(&format!(
                        "the dump uses a client command that cannot run here: {}",
                        line.trim_end()
                    ));
                }
                sql.push_str(&text[copied..t.start]);
                copied = end;
            }
            TokenKind::Word => {
                let word = t.text(text).to_ascii_lowercase();
                if words.is_empty() && word == "delimiter" && server == Server::MySql {
                    return invalid(
                        "the dump uses DELIMITER (triggers or routines); load it with `mysql`",
                    );
                }
                from_stdin |= word == "stdin" && words.last().is_some_and(|w| w == "from");
                if from_stdin && words.first().is_some_and(|w| w == "copy") {
                    return invalid(
                        "the dump uses COPY ... FROM stdin; create it with `pg_dump --inserts`",
                    );
                }
                words.push(word);
            }
            _ => {}
        }
    }
    sql.push_str(&text[copied..]);
    Ok(sql)
}

/// The first word of a statement, in lower case.
fn first_word(stmt: &str) -> String {
    stmt.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

impl Dump {
    /// Checks that the whole dump can run before any of it does.
    pub fn parse(server: Server, text: &str) -> Result<Self, ImportError> {
        Ok(Self {
            sql: clean(server, text)?,
        })
    }

    pub fn statements(&self, server: Server) -> Vec<&str> {
        split_statements_with(&self.sql, &server.lex_rules())
    }

    /// Runs the statements in order, stopping at the first error. The dump
    /// manages its own transactions, so earlier statements stay applied, except
    /// those of a transaction the dump opened and did not finish: that one is
    /// rolled back, rather than left open on the connection.
    pub fn run(
        &self,
        client: &mut dyn Client,
        cancel: &Cancel,
        progress: &mut dyn Progress,
    ) -> Result<String, ImportError> {
        let statements = self.statements(client.server());
        let total = statements.len();
        progress.advance(0, total, "statements");
        let mut opened = false;
        for (i, stmt) in statements.iter().enumerate() {
            let result = cancel
                .check()
                .and_then(|()| Ok(client.execute(stmt).map(drop)?));
            if let Err(e) = result {
                if opened {
                    let _ = client.execute("ROLLBACK");
                }
                return Err(ImportError::Invalid(format!(
                    "statement {} of {total} failed: {e} ({i} ran before it)",
                    i + 1
                )));
            }
            match first_word(stmt).as_str() {
                "begin" | "start" => opened = true,
                "commit" | "end" | "rollback" => opened = false,
                _ => {}
            }
            progress.advance(i + 1, total, "statements");
        }
        let s = if total == 1 { "" } else { "s" };
        Ok(format!("Ran {total} statement{s}."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_restrict_lines_only() {
        let dump = Dump::parse(
            Server::PostgreSql,
            "\\restrict abc\nselect '\n\\x';\n\\unrestrict abc\n",
        )
        .unwrap();
        assert_eq!(dump.statements(Server::PostgreSql), ["select '\n\\x'"]);
    }

    #[test]
    fn rejects_what_needs_the_native_client() {
        for (server, sql) in [
            (
                Server::PostgreSql,
                "COPY public.t (a) FROM stdin;\n1\n\\.\n",
            ),
            (Server::PostgreSql, "\\connect other\n"),
            (Server::MySql, "DELIMITER ;;\n"),
        ] {
            assert!(Dump::parse(server, sql).is_err(), "{sql}");
        }
        assert!(Dump::parse(Server::PostgreSql, "select 'copy from stdin';").is_ok());
    }

    #[test]
    fn keeps_mysql_conditional_comments() {
        let dump = Dump::parse(Server::MySql, "/*!40014 SET FOREIGN_KEY_CHECKS=0 */;\n").unwrap();
        assert_eq!(dump.statements(Server::MySql).len(), 1);
    }
}
