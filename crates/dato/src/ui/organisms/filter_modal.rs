//! Filtering the table behind a result by the selected cell: a modal that
//! shows the `SELECT … WHERE` about to run, with the value to compare as text
//! to edit, and Yes/No to run it.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::client::{ResultSet, Value};
use crate::dialect::Dialect;
use crate::import::data::{quote_ident, quote_text};
use crate::server::Server;
use crate::sql::{Token, TokenKind, tokenize_with};
use crate::ui::atoms::TextBuffer;
use crate::ui::molecules::sql_spans;

/// What a key did to the modal.
#[derive(Debug, PartialEq, Eq)]
pub enum FilterKey {
    Keep,
    Cancel,
    /// Run this statement.
    Run(String),
}

/// The fields and table of a single-table `SELECT`.
fn parse_select(sql: &str, server: Server) -> Option<(String, String)> {
    let tokens: Vec<Token> = tokenize_with(sql, &server.lex_rules())
        .into_iter()
        .filter(|t| {
            !matches!(
                t.kind,
                TokenKind::Whitespace | TokenKind::LineComment | TokenKind::BlockComment
            )
        })
        .collect();
    let is =
        |t: &Token, word: &str| t.kind == TokenKind::Word && t.text(sql).eq_ignore_ascii_case(word);
    let punct = |t: &Token, p: &str| t.kind == TokenKind::Punct && t.text(sql) == p;
    if !is(tokens.first()?, "select") {
        return None;
    }
    let mut depth = 0usize;
    let mut from = None;
    for (i, t) in tokens.iter().enumerate().skip(1) {
        if punct(t, "(") {
            depth += 1;
        } else if punct(t, ")") {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && is(t, "from") {
            from = Some(i);
            break;
        }
    }
    let from = from.filter(|&i| i > 1)?;
    let list = sql[tokens[1].start..tokens[from - 1].end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // `name`, `schema.name` or `db.schema.name`.
    let name = |t: &Token| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent);
    let mut at = from + 1;
    if !name(tokens.get(at)?) {
        return None;
    }
    let mut last = at;
    while tokens.get(at + 1).is_some_and(|t| punct(t, ".")) && tokens.get(at + 2).is_some_and(name)
    {
        at += 2;
        last = at;
    }
    let table = sql[tokens[from + 1].start..tokens[last].end].to_string();
    // Only clauses that a filter can replace may follow the table.
    let rest = &tokens[last + 1..];
    let allowed = |t: &Token| {
        ["where", "order", "limit", "offset", "fetch"]
            .iter()
            .any(|w| is(t, w))
    };
    match rest.first() {
        None => {}
        Some(t) if punct(t, ";") && rest.len() == 1 => {}
        Some(t) if allowed(t) => {}
        _ => return None,
    }
    Some((list, table))
}

/// The table a single-table `SELECT` reads, as written.
pub fn select_table(sql: &str, server: Server) -> Option<String> {
    parse_select(sql, server).map(|(_, table)| table)
}

/// The value as a literal to compare with, `None` for a blob.
fn literal(server: Server, value: &Value) -> Option<String> {
    Some(match value {
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => r.to_string(),
        Value::Numeric(n) => n.clone(),
        Value::Text(t) => quote_text(server, t),
        Value::Null => "NULL".into(),
        Value::Blob(_) => return None,
    })
}

pub struct FilterModal {
    server: Server,
    /// `SELECT <fields> FROM <table> WHERE <column> <op> ` and what follows
    /// the value; the value itself is the input.
    fields: String,
    table: String,
    column: String,
    /// `=`, or `IS` for a NULL.
    op: &'static str,
    input: TextBuffer,
    yes: bool,
}

impl FilterModal {
    /// A filter on the cell at `row`, `col` of `set`, which `sql` produced.
    /// Errs with what to tell the user when it cannot be built.
    pub fn new(
        server: Server,
        sql: &str,
        set: &ResultSet,
        row: usize,
        col: usize,
    ) -> Result<Self, String> {
        let (fields, table) = parse_select(sql, server)
            .ok_or("Filtering works on a result of a single-table SELECT … FROM table")?;
        let column = set
            .columns
            .get(col)
            .filter(|c| !c.is_empty())
            .ok_or("This cell has no column to filter by")?;
        let value = set
            .rows
            .get(row)
            .and_then(|r| r.get(col))
            .ok_or("No cell selected")?;
        let text = literal(server, value).ok_or("A binary value cannot be filtered by")?;
        let mut input = TextBuffer::default();
        input.set(&text);
        Ok(Self {
            server,
            fields,
            table,
            column: quote_ident(server, column),
            op: if matches!(value, Value::Null) {
                "IS"
            } else {
                "="
            },
            input,
            yes: true,
        })
    }

    /// The statement for the value as it stands.
    pub fn statement(&self) -> String {
        format!(
            "SELECT {} FROM {} WHERE {} {} {}",
            self.fields,
            self.table,
            self.column,
            self.op,
            self.input.text().trim()
        )
    }

    /// The statement as lines to show, one clause each.
    fn preview(&self) -> String {
        format!(
            "SELECT {}\nFROM {}\nWHERE {} {} {}",
            self.fields,
            self.table,
            self.column,
            self.op,
            self.input.text()
        )
    }

    pub fn hint(&self) -> &'static str {
        "Filter · ←/→ Yes/No · Enter confirm · Esc cancel · type to change the value"
    }

    pub fn on_key(&mut self, key: KeyEvent) -> FilterKey {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => return FilterKey::Cancel,
            KeyCode::Enter => {
                if !self.yes {
                    return FilterKey::Cancel;
                }
                if !self.input.text().trim().is_empty() {
                    return FilterKey::Run(self.statement());
                }
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Tab
            | KeyCode::BackTab => self.yes = !self.yes,
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('u') if ctrl => self.input.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.input.kill_to_end(),
            KeyCode::Char('w') if ctrl => self.input.delete_word_left(),
            KeyCode::Char('b') if alt => self.input.word_left(),
            KeyCode::Char('f') if alt => self.input.word_right(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Char(c) if !ctrl && !alt => self.input.insert_char(c),
            _ => {}
        }
        FilterKey::Keep
    }

    pub fn draw(&self, f: &mut Frame) {
        let screen = f.area();
        let width = 80.min(screen.width * 9 / 10).max(30).min(screen.width);
        let height = 15.min(screen.height);
        let rect = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(" Filter by cell ");
        let inner = block.inner(rect);
        f.render_widget(Clear, rect);
        f.render_widget(block, rect);
        let dim = Style::default().fg(Color::DarkGray);
        let [sql, _, label, field, _, buttons, _, hint] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(0),
            Constraint::Length(1),
        ])
        .areas(inner);

        let lines: Vec<Line> = self
            .preview()
            .split('\n')
            .map(|l| Line::from(sql_spans(l, self.server)))
            .collect();
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), sql);

        f.render_widget(
            Paragraph::new(Line::styled(format!("{} {}", self.column, self.op), dim)),
            label,
        );
        // The value, scrolled so that the cursor is always in view.
        let text = self.input.text();
        let room = field.width.saturating_sub(3) as usize;
        let (_, col) = self.input.position();
        let skip = col.saturating_sub(room);
        let mut shown = String::new();
        let mut width_so_far = 0;
        for c in text.chars() {
            let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if width_so_far >= skip && width_so_far + w <= skip + room {
                shown.push(c);
            }
            width_so_far += w;
        }
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("> ", Style::default().fg(Color::Cyan)),
                Span::raw(shown),
            ])),
            field,
        );
        let button = |label: &str, on: bool, color: Color| {
            let style = if on {
                Style::default()
                    .fg(Color::Black)
                    .bg(color)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(color)
            };
            Span::styled(format!(" {label} "), style)
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("Run it?  "),
                button("Yes", self.yes, Color::Green),
                Span::raw("  "),
                button("No", !self.yes, Color::Red),
            ])),
            buttons,
        );
        f.render_widget(
            Paragraph::new(Line::styled("←/→ switch · Enter confirm · Esc cancel", dim)),
            hint,
        );
        let at = UnicodeWidthStr::width("> ") as u16 + (col - skip) as u16;
        f.set_cursor_position(Position::new(
            (field.x + at).min(field.x + field.width.saturating_sub(1)),
            field.y,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ColumnMeta;

    fn set() -> ResultSet {
        ResultSet {
            columns: vec!["id".into(), "name".into(), "note".into()],
            meta: vec![ColumnMeta::default(); 3],
            rows: vec![vec![
                Value::Integer(7),
                Value::Text("O'Neil".into()),
                Value::Null,
            ]],
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn reads_fields_and_table_of_a_simple_select() {
        let s = Server::Sqlite;
        let p = |q| parse_select(q, s);
        assert_eq!(p("select * from users"), Some(("*".into(), "users".into())));
        assert_eq!(
            p("SELECT id,\n  name FROM main.\"my t\" WHERE id > 3 ORDER BY id;"),
            Some(("id, name".into(), "main.\"my t\"".into()))
        );
        assert_eq!(
            p("select count(*), max(a) from t limit 5"),
            Some(("count(*), max(a)".into(), "t".into()))
        );
        // Joins, groups, several tables and non-selects have no one table.
        assert_eq!(p("select * from a join b on a.id = b.id"), None);
        assert_eq!(p("select * from a, b"), None);
        assert_eq!(p("select a, count(*) from t group by a"), None);
        assert_eq!(p("select * from (select 1) x"), None);
        assert_eq!(p("update t set a = 1"), None);
        assert_eq!(p("select 1"), None);
    }

    #[test]
    fn builds_the_statement_from_the_cell() {
        let m = FilterModal::new(
            Server::Sqlite,
            "select id, name from users where id < 9",
            &set(),
            0,
            1,
        )
        .unwrap();
        assert_eq!(
            m.statement(),
            "SELECT id, name FROM users WHERE \"name\" = 'O''Neil'"
        );
        let m = FilterModal::new(Server::MySql, "select * from users", &set(), 0, 0).unwrap();
        assert_eq!(m.statement(), "SELECT * FROM users WHERE `id` = 7");
        let m = FilterModal::new(Server::Sqlite, "select * from users", &set(), 0, 2).unwrap();
        assert_eq!(m.statement(), "SELECT * FROM users WHERE \"note\" IS NULL");
    }

    #[test]
    fn refuses_what_it_cannot_filter() {
        let err = |sql: &str| FilterModal::new(Server::Sqlite, sql, &set(), 0, 0).err();
        assert!(
            err("select * from a join b")
                .unwrap()
                .contains("single-table")
        );
        let mut blob = set();
        blob.rows[0][0] = Value::Blob(vec![1]);
        let e = FilterModal::new(Server::Sqlite, "select * from t", &blob, 0, 0).err();
        assert!(e.unwrap().contains("binary"));
    }

    #[test]
    fn the_value_can_be_edited_and_yes_runs_it() {
        let mut m = FilterModal::new(Server::Sqlite, "select * from users", &set(), 0, 0).unwrap();
        // The value starts as the cell's.
        assert_eq!(m.input.text(), "7");
        m.on_key(key(KeyCode::Backspace));
        for c in "42".chars() {
            m.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            FilterKey::Run("SELECT * FROM users WHERE \"id\" = 42".into())
        );
        // Arrows switch to No, which cancels; Esc cancels too.
        m.on_key(key(KeyCode::Right));
        assert_eq!(m.on_key(key(KeyCode::Enter)), FilterKey::Cancel);
        m.on_key(key(KeyCode::Left));
        assert!(m.yes);
        assert_eq!(m.on_key(key(KeyCode::Esc)), FilterKey::Cancel);
        // An empty value is not run.
        for _ in 0..3 {
            m.on_key(key(KeyCode::Backspace));
        }
        assert_eq!(m.on_key(key(KeyCode::Enter)), FilterKey::Keep);
    }
}
