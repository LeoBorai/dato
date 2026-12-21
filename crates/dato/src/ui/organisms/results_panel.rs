//! Panel 2: what the statements returned, one result at a time. A table
//! keeps its header in place, and its rows have a selected cell.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState};

use super::cell_modal::CellModal;
use super::copy_menu::CopyFormat;
use super::filter_modal::select_table;
use super::table_wrap::{is_boxed_table, wrap_table};
use crate::client::ResultSet;
use crate::paging::ResultPage;
use crate::render::{Format, cell_text, inserts_to_string, render_to_string, row_json};
use crate::server::Server;
use crate::ui::atoms::line_style::patch_range;
use crate::ui::atoms::{ansi, clipboard, panel_block};
use crate::ui::molecules::TableLines;

/// Results kept, one per statement run.
const KEPT: usize = 100;
/// Columns moved by Left/Right in text that is not a table.
const H_STEP: usize = 8;

/// What one statement produced.
pub struct Group {
    /// The statement as typed.
    pub sql: String,
    pub entries: Vec<Entry>,
}

/// One thing in a result.
pub enum Entry {
    /// Text with color escapes.
    Text(String),
    /// A boxed table, which can be wrapped, and the page it belongs to.
    Table {
        text: String,
        page: Option<Box<ResultPage>>,
        /// The rows behind `text`, when the shell draws them itself.
        set: Option<ResultSet>,
    },
    Status(String),
    Error(String),
}

impl Entry {
    /// The entry as lines of the console.
    pub fn into_lines(self) -> Vec<Line<'static>> {
        match self {
            Entry::Text(t) => ansi::parse(&t),
            Entry::Table { text, .. } => ansi::parse(&text),
            Entry::Status(s) => vec![Line::styled(s, Style::default().fg(Color::DarkGray))],
            Entry::Error(e) => vec![Line::styled(
                format!("⚠ Error: {e}"),
                Style::default().fg(Color::Red),
            )],
        }
    }
}

/// What a key in the results asks of the page.
pub enum ResultsKey {
    Done,
    /// Focus panel `1`, `2` or `3`.
    Focus(char),
    /// Back to the editor.
    Editor,
    /// Turn the page: next (`true`) or previous.
    Turn(bool),
    /// Open a cell.
    Open(Box<CellModal>),
    /// Say something in the footer.
    Notice(String),
    /// Ask which format to copy every row in.
    CopyAll,
    /// Filter the table by the selected cell: `true` runs the filter at once,
    /// `false` asks first.
    Filter(bool),
}

#[derive(Default)]
pub struct ResultsPanel {
    /// One group per statement run; `shown` is the one on screen.
    pub groups: Vec<Group>,
    pub shown: usize,
    pub wrapped: bool,
    /// Where it was drawn, for mouse clicks.
    pub area: Rect,
    /// First visible line of the body, and first visible column.
    scroll: usize,
    left: usize,
    /// Measured by the last draw.
    view_h: usize,
    view_w: usize,
    total: usize,
    content_w: usize,
    /// The selected row, and the column of the selected cell.
    hover: Option<usize>,
    cell: usize,
    /// Where the columns lie, the row each body line belongs to, and where
    /// the body starts, as of the last draw.
    cols: Vec<(usize, usize)>,
    row_at: Vec<Option<usize>>,
    body_y: u16,
}

impl ResultsPanel {
    /// Starts the result of a statement and shows it from the top.
    pub fn begin(&mut self, sql: String) {
        self.groups.push(Group {
            sql,
            entries: Vec::new(),
        });
        if self.groups.len() > KEPT {
            self.groups.remove(0);
        }
        self.show(self.groups.len() - 1);
    }

    pub fn show(&mut self, index: usize) {
        self.shown = index.min(self.groups.len().saturating_sub(1));
        self.scroll = 0;
        self.left = 0;
        self.hover = None;
        self.cell = 0;
    }

    /// Adds to the newest result.
    pub fn push(&mut self, entry: Entry) {
        if self.groups.is_empty() {
            self.begin(String::new());
        }
        if let Some(group) = self.groups.last_mut() {
            group.entries.push(entry);
        }
        self.shown = self.groups.len() - 1;
    }

    pub fn clear(&mut self) {
        self.groups.clear();
        self.shown = 0;
    }

    /// Drops the timing line of the result on screen.
    pub fn drop_status(&mut self) {
        if let Some(group) = self.groups.get_mut(self.shown) {
            group.entries.retain(|e| !matches!(e, Entry::Status(_)));
        }
    }

    /// Shows the table `n` back from the newest, if there is one.
    pub fn recall(&mut self, n: usize) -> bool {
        let found = self
            .groups
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, g)| g.entries.iter().any(|e| matches!(e, Entry::Table { .. })))
            .nth(n.saturating_sub(1))
            .map(|(i, _)| i);
        if let Some(i) = found {
            self.show(i);
        }
        found.is_some()
    }

    /// Resets what scrolling and selecting know, as after a page turn.
    pub fn rewind(&mut self) {
        self.hover = None;
        self.scroll = 0;
    }

    /// The result on screen as lines: the header of a table stays apart so it
    /// can stay put, and the body is compact, one block of lines per row.
    fn build(&self, width: usize) -> TableLines {
        let mut built = TableLines::default();
        let Some(group) = self.groups.get(self.shown) else {
            return built;
        };
        for entry in &group.entries {
            match entry {
                Entry::Text(t) => built.plain(ansi::parse(t)),
                Entry::Table { text, set, .. } => {
                    // Asked of the table as rendered: wrapped, a header can take more
                    // lines than `is_boxed_table` looks at.
                    let boxed = is_boxed_table(text);
                    let text = if self.wrapped {
                        wrap_table(text, width).unwrap_or_else(|| text.clone())
                    } else {
                        text.clone()
                    };
                    let lines = ansi::parse(&text);
                    if set.is_some() && built.sticky.is_empty() && boxed {
                        built.table(lines);
                    } else {
                        built.plain(lines);
                    }
                }
                // The timing line goes in the panel title, not the view.
                Entry::Status(_) => {}
                Entry::Error(e) => {
                    let text = format!("⚠ Error: {e}");
                    built.plain(vec![Line::styled(text, Style::default().fg(Color::Red))]);
                }
            }
        }
        built
    }

    pub fn current_page(&self) -> Option<&ResultPage> {
        self.groups
            .get(self.shown)?
            .entries
            .iter()
            .find_map(|e| match e {
                Entry::Table { page: Some(p), .. } => Some(p.as_ref()),
                _ => None,
            })
    }

    /// The rows of the result on screen.
    pub fn current_set(&self) -> Option<&ResultSet> {
        self.groups
            .get(self.shown)?
            .entries
            .iter()
            .find_map(|e| match e {
                Entry::Table { set: Some(s), .. } => Some(s),
                _ => None,
            })
    }

    fn has_rows(&self) -> bool {
        self.row_at.iter().any(Option::is_some)
    }

    fn select_row(&mut self, row: isize) {
        let count = self.row_at.iter().flatten().max().map_or(0, |m| m + 1);
        if count == 0 {
            return;
        }
        let row = row.clamp(0, count as isize - 1) as usize;
        self.hover = Some(row);
        let first = self.row_at.iter().position(|r| *r == Some(row));
        let last = self.row_at.iter().rposition(|r| *r == Some(row));
        if let (Some(first), Some(last)) = (first, last) {
            if first < self.scroll {
                self.scroll = first;
            } else if last >= self.scroll + self.view_h {
                self.scroll = (last + 1).saturating_sub(self.view_h);
            }
        }
    }

    /// Selects the row drawn under the screen row `y`, if there is one.
    pub fn click(&mut self, y: u16) {
        let row = y
            .checked_sub(self.body_y)
            .and_then(|d| self.row_at.get(d as usize + self.scroll))
            .copied()
            .flatten();
        if let Some(row) = row {
            self.select_row(row as isize);
        }
    }

    /// Copies the selected cell's value; says what happened.
    fn copy_cell(&self) -> String {
        let (Some(set), Some(row)) = (self.current_set(), self.hover) else {
            return "Select a cell first: hover it or use Up/Down".into();
        };
        let col = self.cell.min(set.columns.len().saturating_sub(1));
        let Some(text) = cell_text(set, row, col) else {
            return "Nothing to copy: no such cell".into();
        };
        clipboard::copy(&text.raw);
        "Copied the cell".into()
    }

    /// Copies the selected row as JSON; says what happened.
    fn copy_row(&self) -> String {
        let (Some(set), Some(row)) = (self.current_set(), self.hover) else {
            return "Select a row first: hover it or use Up/Down".into();
        };
        clipboard::copy(&row_json(set, row).unwrap_or_default());
        format!("Copied row {} as JSON", row + 1)
    }

    /// Copies every row in `format`; says what happened.
    pub fn copy_all(&self, format: CopyFormat, server: Server) -> String {
        let Some(set) = self.current_set() else {
            return "Nothing to copy: the result has no rows".into();
        };
        let text = match format {
            CopyFormat::Csv => render_to_string(set, Format::Csv),
            CopyFormat::Json => render_to_string(set, Format::Json),
            CopyFormat::Sql => {
                let sql = self.groups.get(self.shown).map_or("", |g| g.sql.as_str());
                let table = select_table(sql, server).unwrap_or_else(|| "table_name".into());
                inserts_to_string(set, server, &table)
            }
        };
        clipboard::copy(&text);
        format!("Copied all {} rows as {}", set.rows.len(), format.name())
    }

    /// Selects the cell `delta` columns away and brings it into view.
    fn move_cell(&mut self, delta: isize) {
        let last = self.cols.len().saturating_sub(1);
        self.cell = self.cell.saturating_add_signed(delta).min(last);
        if let Some(&(from, to)) = self.cols.get(self.cell) {
            if from < self.left || to - from > self.view_w {
                self.left = from;
            } else if to > self.left + self.view_w {
                self.left = to - self.view_w;
            }
        }
    }

    /// The statement behind the shown result, its rows, and the selected row
    /// and column.
    pub fn selected(&self) -> Option<(&str, &ResultSet, usize, usize)> {
        let (set, row) = (self.current_set()?, self.hover?);
        let col = self.cell.min(set.columns.len().saturating_sub(1));
        Some((self.groups.get(self.shown)?.sql.as_str(), set, row, col))
    }

    /// The selected cell, opened.
    fn open_cell(&self) -> Option<CellModal> {
        let (set, row) = (self.current_set()?, self.hover?);
        CellModal::open(set, row, self.cell.min(set.columns.len().saturating_sub(1)))
    }

    fn max_scroll(&self) -> usize {
        self.total.saturating_sub(self.view_h)
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.max_scroll();
        self.scroll = self.scroll.saturating_add_signed(delta).min(max);
    }

    /// Scrolls by the page the last draw measured: up or down.
    pub fn page(&mut self, down: bool) {
        let page = self.view_h.saturating_sub(1).max(1) as isize;
        self.scroll_by(if down { page } else { -page });
    }

    fn scroll_left(&mut self, delta: isize) {
        let max = self.content_w.saturating_sub(self.view_w);
        self.left = self.left.saturating_add_signed(delta).min(max);
    }

    pub fn on_key(&mut self, key: KeyEvent) -> ResultsKey {
        let page = self.view_h.saturating_sub(1).max(1) as isize;
        // macOS terminals without "Option as Meta" send Option+y as `¥`.
        if key.code == KeyCode::Char('¥') && self.current_set().is_some() {
            return ResultsKey::CopyAll;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
        {
            if key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('y' | 'Y'))
                && self.current_set().is_some()
            {
                return ResultsKey::CopyAll;
            }
            return match key.code {
                KeyCode::Left => ResultsKey::Turn(false),
                KeyCode::Right => ResultsKey::Turn(true),
                _ => ResultsKey::Done,
            };
        }
        match key.code {
            KeyCode::Char(c @ '1'..='3') => return ResultsKey::Focus(c),
            KeyCode::Enter if self.has_rows() && self.hover.is_some() => {
                return self
                    .open_cell()
                    .map_or(ResultsKey::Done, |c| ResultsKey::Open(Box::new(c)));
            }
            KeyCode::Char('q' | 'i') | KeyCode::Esc | KeyCode::Enter => {
                return ResultsKey::Editor;
            }
            KeyCode::Up | KeyCode::Char('k') if self.has_rows() => {
                let at = self.hover.map_or(0, |h| h as isize - 1);
                self.select_row(at);
            }
            KeyCode::Down | KeyCode::Char('j') if self.has_rows() => {
                let at = self.hover.map_or(0, |h| h as isize + 1);
                self.select_row(at);
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::Char(c @ ('f' | 'F')) if self.has_rows() && self.hover.is_some() => {
                return ResultsKey::Filter(c == 'F');
            }
            KeyCode::Char('y') => return ResultsKey::Notice(self.copy_cell()),
            KeyCode::Char('Y') => return ResultsKey::Notice(self.copy_row()),
            KeyCode::Left | KeyCode::Char('h') if self.has_rows() => self.move_cell(-1),
            KeyCode::Right | KeyCode::Char('l') if self.has_rows() => self.move_cell(1),
            KeyCode::Home if self.has_rows() => self.move_cell(isize::MIN / 2),
            KeyCode::End if self.has_rows() => self.move_cell(isize::MAX / 2),
            KeyCode::Left | KeyCode::Char('h') => self.scroll_left(-(H_STEP as isize)),
            KeyCode::Right | KeyCode::Char('l') => self.scroll_left(H_STEP as isize),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::Char('g') if self.has_rows() => self.select_row(0),
            KeyCode::Char('G') if self.has_rows() => self.select_row(isize::MAX / 2),
            KeyCode::Char('g') => self.scroll_by(-(self.total as isize)),
            KeyCode::Char('G') => self.scroll_by(self.total as isize),
            KeyCode::Home => self.left = 0,
            KeyCode::End => self.scroll_left(self.content_w as isize),
            KeyCode::Char('w') => self.wrapped = !self.wrapped,
            KeyCode::Char('[') | KeyCode::Char('p') => self.show(self.shown.saturating_sub(1)),
            KeyCode::Char(']') | KeyCode::Char('n') => self.show(self.shown + 1),
            _ => {}
        }
        ResultsKey::Done
    }

    pub fn draw(&mut self, f: &mut Frame, area: Rect, focused: bool, loading: bool) {
        self.area = area;
        let mut title = " [2] Results".to_string();
        if !self.groups.is_empty() {
            title += &format!(" {}/{}", self.shown + 1, self.groups.len());
            let sql = self.groups[self.shown]
                .sql
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let room = (area.width as usize).saturating_sub(title.len() + 30);
            if !sql.is_empty() && room > 8 {
                let cut: String = sql.chars().take(room).collect();
                let dots = if cut.chars().count() < sql.chars().count() {
                    "…"
                } else {
                    ""
                };
                title += &format!(" · {cut}{dots}");
            }
        }
        let outer = panel_block(String::new(), focused);
        let inner = outer.inner(area);
        let built = self.build(inner.width as usize);
        let sticky = built.sticky.len().min(inner.height as usize);
        self.view_h = (inner.height as usize).saturating_sub(sticky);
        self.view_w = inner.width as usize;
        self.total = built.body.len();
        self.content_w = built
            .sticky
            .iter()
            .chain(&built.body)
            .map(Line::width)
            .max()
            .unwrap_or(0);
        self.scroll = self.scroll.min(self.max_scroll());
        self.left = self.left.min(self.content_w.saturating_sub(self.view_w));
        self.row_at = built.row_at;
        self.cols = built.cols.clone();
        self.cell = self.cell.min(self.cols.len().saturating_sub(1));
        self.body_y = inner.y + sticky as u16;
        let rows = self.row_at.iter().flatten().max().map(|m| m + 1);
        if loading {
            title += " · ⟳ Loading page...";
        } else if let Some(p) = self.current_page().filter(|p| p.is_partial()) {
            title += &format!(" · {} (row_limit {})", p.summary(), p.limit);
        }
        if let Some(rows) = rows {
            self.hover = self.hover.filter(|h| *h < rows);
            if focused && self.hover.is_none() {
                self.hover = Some(0);
            }
            let at = self.hover.map_or(String::new(), |h| format!("{}/", h + 1));
            title += &format!(" · row {at}{rows}");
        } else {
            self.hover = None;
        }
        if let Some(group) = self.groups.get(self.shown) {
            for e in &group.entries {
                if let Entry::Status(s) = e {
                    title += &format!(" · {s}");
                }
            }
        }
        if self.total > self.view_h {
            let end = (self.scroll + self.view_h).min(self.total);
            title += &format!(" · lines {}-{end} of {}", self.scroll + 1, self.total);
        }
        if self.content_w > self.view_w {
            let end = (self.left + self.view_w).min(self.content_w);
            title += &format!(" · cols {}-{end} of {}", self.left + 1, self.content_w);
        }
        title.push(' ');
        f.render_widget(outer.title(title), area);

        let head = Rect::new(inner.x, inner.y, inner.width, sticky as u16);
        let body = Rect::new(
            inner.x,
            inner.y + sticky as u16,
            inner.width,
            self.view_h as u16,
        );
        f.render_widget(
            Paragraph::new(built.sticky).scroll((0, self.left as u16)),
            head,
        );
        // The same colors as the selected suggestion.
        let highlight = Style::default().bg(Color::Cyan).fg(Color::Black);
        let visible: Vec<Line> = built
            .body
            .into_iter()
            .enumerate()
            .skip(self.scroll)
            .take(self.view_h)
            .map(|(i, mut line)| {
                if let (Some(r), Some(h)) = (self.row_at[i], self.hover)
                    && r == h
                    && focused
                {
                    // Only the selected cell; the whole row when it is unknown.
                    match self.cols.get(self.cell) {
                        Some(&(from, to)) => patch_range(&mut line, from, to, highlight),
                        None => patch_range(&mut line, 0, usize::MAX, highlight),
                    }
                }
                line
            })
            .collect();
        f.render_widget(Paragraph::new(visible).scroll((0, self.left as u16)), body);
        if self.total > self.view_h {
            let mut state = ScrollbarState::new(self.total - self.view_h).position(self.scroll);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                Rect::new(area.x, body.y, area.width, body.height).inner(Margin {
                    vertical: 0,
                    horizontal: 0,
                }),
                &mut state,
            );
        }
    }
}
