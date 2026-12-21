//! A cell opened to be read in full: wrapped, with JSON pretty-printed and
//! colored, and a find bar.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::client::{ForeignKey, ResultSet, Value};
use crate::render::cell_text;
use crate::ui::atoms::clipboard;
use crate::ui::atoms::json_style::json_styles;
use crate::ui::molecules::{FindText, wrap_lines};

/// What a key did to the modal.
#[derive(Debug, PartialEq, Eq)]
pub enum CellKey {
    Keep,
    Close,
    /// The text on screen went to the clipboard.
    Copied,
    /// Run this statement, which reads the row the cell refers to.
    Goto(String),
}

/// The statement that reads the row a foreign key value refers to, when the
/// value can be written as a literal.
fn reference_sql(fk: &ForeignKey, value: &Value) -> Option<String> {
    let literal = match value {
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => r.to_string(),
        Value::Numeric(n) => n.clone(),
        Value::Text(t) => format!("'{}'", t.replace('\'', "''")),
        Value::Null | Value::Blob(_) => return None,
    };
    Some(format!(
        "SELECT * FROM {t} WHERE {t}.{c} = {literal}",
        t = fk.ref_table,
        c = fk.ref_column
    ))
}

/// Share of the screen the modal takes at least in width, and at most in
/// both directions, in percent.
const MIN_WIDTH_SHARE: u16 = 50;
const MAX_SHARE: u16 = 80;

/// Half the screen, growing to 80% when the longest line needs it.
fn modal_width(screen: u16, longest_line: usize) -> u16 {
    let min = (screen * MIN_WIDTH_SHARE / 100).max(20).min(screen);
    let max = (screen * MAX_SHARE / 100).max(min);
    let wanted = u16::try_from(longest_line.saturating_add(2)).unwrap_or(u16::MAX);
    wanted.clamp(min, max)
}

/// As tall as the text, up to 80% of the screen; the rest scrolls. Adds the
/// two borders and the find bar.
fn modal_height(screen: u16, text_lines: usize) -> u16 {
    let max = (screen * MAX_SHARE / 100).max(6).min(screen);
    let wanted = u16::try_from(text_lines.saturating_add(3)).unwrap_or(u16::MAX);
    wanted.clamp(6.min(max), max)
}

pub struct CellModal {
    /// Column name, type and row, for the title.
    title: String,
    raw: String,
    /// The document pretty-printed, when the cell is JSON.
    pretty: Option<String>,
    show_pretty: bool,
    /// First line shown, among the wrapped lines.
    scroll: usize,
    find: FindText,
    /// Size of the text area at the last draw.
    height: usize,
    /// Where the value points when the column is a foreign key: the table and
    /// column, and the statement that reads that row.
    reference: Option<(String, String)>,
    goto: Option<String>,
}

impl CellModal {
    /// The cell at `row`, `col` of `set`.
    pub fn open(set: &ResultSet, row: usize, col: usize) -> Option<Self> {
        let text = cell_text(set, row, col)?;
        let ty = set
            .meta
            .get(col)
            .and_then(|m| m.type_name.clone())
            .map_or(String::new(), |t| format!(" ({t})"));
        let title = format!(
            "{}{ty} · row {}",
            set.columns.get(col).map_or("", String::as_str),
            row + 1
        );
        let fk = set.meta.get(col).and_then(|m| m.foreign_key.as_ref());
        let goto = fk.and_then(|fk| reference_sql(fk, set.rows.get(row)?.get(col)?));
        Some(Self {
            reference: fk
                .filter(|_| goto.is_some())
                .map(|fk| (fk.ref_table.clone(), fk.ref_column.clone())),
            goto,
            title,
            show_pretty: text.pretty.is_some(),
            raw: text.raw,
            pretty: text.pretty,
            scroll: 0,
            find: FindText::default(),
            height: 10,
        })
    }

    /// What the footer says while the modal is open.
    pub fn hint(&self) -> String {
        let go = if self.goto.is_some() {
            "Enter go to reference · "
        } else {
            ""
        };
        format!(
            "Cell · {go}Esc close · Tab JSON pretty/raw · / find · n/N next/previous · ↑/↓ PgUp/PgDn scroll · y copy"
        )
    }

    fn text(&self) -> &str {
        match (&self.pretty, self.show_pretty) {
            (Some(p), true) => p,
            _ => &self.raw,
        }
    }

    fn refind(&mut self) {
        let text = self.text().to_string();
        self.find.find(&text);
    }

    pub fn on_key(&mut self, key: KeyEvent) -> CellKey {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.find.typing {
            let text = self.text().to_string();
            self.find.on_typing_key(key, &text);
            return CellKey::Keep;
        }
        let page = self.height.saturating_sub(1).max(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if self.find.query.is_empty() {
                    return CellKey::Close;
                }
                let text = self.text().to_string();
                self.find.clear(&text);
            }
            KeyCode::Tab | KeyCode::Char('p') if self.pretty.is_some() => {
                self.show_pretty = !self.show_pretty;
                self.scroll = 0;
                self.refind();
            }
            KeyCode::Enter => {
                if let Some(sql) = self.goto.clone() {
                    return CellKey::Goto(sql);
                }
            }
            KeyCode::Char('/') => self.find.typing = true,
            KeyCode::Char('f') if ctrl => self.find.typing = true,
            KeyCode::Char('n') => self.find.step(true),
            KeyCode::Char('N') => self.find.step(false),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll += 1,
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll += page,
            KeyCode::Char('g') | KeyCode::Home => self.scroll = 0,
            KeyCode::Char('G') | KeyCode::End => self.scroll = usize::MAX / 2,
            KeyCode::Char('y') => {
                clipboard::copy(self.text());
                return CellKey::Copied;
            }
            _ => {}
        }
        CellKey::Keep
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let screen = f.area();
        let longest = self
            .text()
            .split('\n')
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(0);
        let width = modal_width(screen.width, longest);
        let wrapped = wrap_lines(self.text(), width.saturating_sub(2).max(1) as usize).len();
        let height = modal_height(screen.height, wrapped);
        let rect = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let mode = match (&self.pretty, self.show_pretty) {
            (Some(_), true) => " · JSON pretty (Tab: raw)",
            (Some(_), false) => " · JSON raw (Tab: pretty)",
            _ => "",
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(format!(" {}{mode} ", self.title));
        let inner = block.inner(rect);
        f.render_widget(Clear, rect);
        f.render_widget(block, rect);
        if inner.height < 2 {
            return;
        }
        let text_h = inner.height as usize - 1;
        let lines = wrap_lines(self.text(), inner.width as usize);
        self.height = text_h;
        if self.find.reveal {
            self.find.reveal = false;
            if let Some(&(li, cs, _)) = self.find.matches.get(self.find.current)
                && let Some(at) = lines
                    .iter()
                    .position(|&(l, a, b)| l == li && cs >= a && (cs < b || (a == b && cs == a)))
                    .or_else(|| lines.iter().position(|&(l, _, _)| l == li))
                && (at < self.scroll || at >= self.scroll + text_h)
            {
                self.scroll = at.saturating_sub(text_h / 2);
            }
        }
        self.scroll = self.scroll.min(lines.len().saturating_sub(text_h));

        let source: Vec<Vec<char>> = self
            .text()
            .split('\n')
            .map(|l| l.chars().collect())
            .collect();
        let base: Vec<Vec<Style>> = if self.pretty.is_some() {
            source.iter().map(|l| json_styles(l)).collect()
        } else {
            Vec::new()
        };
        let found = Style::default().bg(Color::Yellow).fg(Color::Black);
        let here = Style::default().bg(Color::Cyan).fg(Color::Black);
        let shown: Vec<Line> = lines
            .iter()
            .skip(self.scroll)
            .take(text_h)
            .map(|&(li, a, b)| {
                let mut spans: Vec<Span> = Vec::new();
                let mut run = String::new();
                let mut run_style = Style::default();
                for (k, ch) in source[li][a..b].iter().enumerate() {
                    let at = a + k;
                    let style = self
                        .find
                        .matches
                        .iter()
                        .enumerate()
                        .find(|&(_, &(l, s, e))| l == li && at >= s && at < e)
                        .map_or_else(
                            || {
                                base.get(li)
                                    .and_then(|s| s.get(at))
                                    .copied()
                                    .unwrap_or_default()
                            },
                            |(m, _)| if m == self.find.current { here } else { found },
                        );
                    if style != run_style && !run.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut run), run_style));
                    }
                    run_style = style;
                    run.push(*ch);
                }
                if !run.is_empty() {
                    spans.push(Span::styled(run, run_style));
                }
                Line::from(spans)
            })
            .collect();
        f.render_widget(
            Paragraph::new(shown),
            Rect::new(inner.x, inner.y, inner.width, text_h as u16),
        );
        let bar = match &self.reference {
            Some((table, column)) if !self.find.typing && self.find.query.is_empty() => {
                Line::from(vec![
                    Span::styled(
                        "Enter",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" Go to reference "),
                    Span::styled(
                        format!("→ {table}.{column} · / find · y copy · Esc close"),
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            }
            _ => self.find.bar(),
        };
        f.render_widget(
            Paragraph::new(bar),
            Rect::new(inner.x, inner.y + text_h as u16, inner.width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fk() -> ForeignKey {
        ForeignKey {
            column: "user_id".into(),
            ref_table: "users".into(),
            ref_column: "id".into(),
        }
    }

    #[test]
    fn modal_is_half_the_screen_and_grows_to_eighty_percent() {
        assert_eq!(modal_width(100, 5), 50);
        assert_eq!(modal_width(100, 60), 62);
        assert_eq!(modal_width(100, 500), 80);
    }

    #[test]
    fn modal_is_as_tall_as_the_text_up_to_eighty_percent() {
        assert_eq!(modal_height(50, 1), 6);
        assert_eq!(modal_height(50, 10), 13);
        assert_eq!(modal_height(50, 500), 40);
    }

    #[test]
    fn reference_reads_the_row_the_value_points_to() {
        assert_eq!(
            reference_sql(&fk(), &Value::Integer(7)).as_deref(),
            Some("SELECT * FROM users WHERE users.id = 7")
        );
        assert_eq!(
            reference_sql(&fk(), &Value::Text("o'neil".into())).as_deref(),
            Some("SELECT * FROM users WHERE users.id = 'o''neil'")
        );
        assert_eq!(reference_sql(&fk(), &Value::Null), None);
        assert_eq!(reference_sql(&fk(), &Value::Blob(vec![1])), None);
    }
}
