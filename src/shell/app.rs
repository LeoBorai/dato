use std::io::{self, Stdout, Write};
use std::time::Duration;

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear as ClearWidget, List, ListItem, ListState, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState,
};
use ratatui::{Frame, Terminal};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::ansi;
use super::buffer::Buffer;
use super::clipboard;
use super::history::InputHistory;
use crate::client::ResultSet;
use crate::editor::{Candidate, Kind, candidates, external, spans_with};
use crate::paging::ResultPage;
use crate::paths;
use crate::render::{Format, cell_text, render_to_string, row_json, stacked_table};
use crate::server::Server;
use crate::tui::session::{Output, PromptInfo, Session};
use crate::tui::{self, interrupt};
use crate::ui::organisms::{is_boxed_table, wrap_table};

/// Results kept, one per statement run.
const KEPT: usize = 100;
/// Share of the body the query panel takes while typing, in percent.
const EDITOR_SHARE: u16 = 30;
/// And while the results are focused, which gives them 80%.
const EDITOR_SHARE_RESULTS: u16 = 20;
/// Most suggestions shown at once.
const MENU_ROWS: usize = 10;
/// Cells moved by Left/Right in the results pane.
const H_STEP: usize = 8;

/// What one statement produced.
struct Group {
    /// The statement as typed.
    sql: String,
    entries: Vec<Entry>,
}

/// One thing in the results panel.
enum Entry {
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

/// The style of each character of a line of JSON.
fn json_styles(line: &[char]) -> Vec<Style> {
    let key = Style::default().fg(Color::LightBlue);
    let string = Style::default().fg(Color::Green);
    let number = Style::default().fg(Color::Yellow);
    let literal = Style::default().fg(Color::Magenta);
    let punct = Style::default().fg(Color::DarkGray);
    let n = line.len();
    let mut out = vec![Style::default(); n];
    let mut i = 0;
    while i < n {
        let c = line[i];
        let mut end = i + 1;
        if c == '"' {
            while end < n && line[end] != '"' {
                end += if line[end] == '\\' { 2 } else { 1 };
            }
            end = (end + 1).min(n);
            let next = line[end..].iter().find(|c| **c != ' ');
            let style = if next == Some(&':') { key } else { string };
            out[i..end].fill(style);
        } else if c.is_ascii_digit() || c == '-' {
            while end < n && (line[end].is_ascii_digit() || ".eE+-".contains(line[end])) {
                end += 1;
            }
            out[i..end].fill(number);
        } else if c.is_alphabetic() {
            while end < n && line[end].is_alphabetic() {
                end += 1;
            }
            let word: String = line[i..end].iter().collect();
            if matches!(word.as_str(), "true" | "false" | "null") {
                out[i..end].fill(literal);
            }
        } else if "{}[],:".contains(c) {
            out[i] = punct;
        }
        i = end;
    }
    out
}

/// A cell opened in a modal, to be read in full.
struct CellView {
    /// Column name, type and row, for the title.
    title: String,
    raw: String,
    /// The document pretty-printed, when the cell is JSON.
    pretty: Option<String>,
    show_pretty: bool,
    /// First line shown, among the wrapped lines.
    scroll: usize,
    /// Text typed to find, whether it is being typed, and where it matches:
    /// line, first and last character.
    query: String,
    typing: bool,
    matches: Vec<(usize, usize, usize)>,
    current: usize,
    /// Scroll to the current match on the next draw.
    reveal: bool,
    /// Size of the text area at the last draw.
    height: usize,
}

impl CellView {
    fn text(&self) -> &str {
        match (&self.pretty, self.show_pretty) {
            (Some(p), true) => p,
            _ => &self.raw,
        }
    }

    /// The text cut into lines of at most `width` characters: the line it
    /// comes from, and the characters it takes.
    fn wrapped(&self, width: usize) -> Vec<(usize, usize, usize)> {
        let width = width.max(1);
        let mut out = Vec::new();
        for (i, line) in self.text().split('\n').enumerate() {
            let n = line.chars().count();
            let mut from = 0;
            loop {
                let to = (from + width).min(n);
                out.push((i, from, to));
                if to >= n {
                    break;
                }
                from = to;
            }
        }
        out
    }

    /// Looks for the query again, ignoring case, and goes to the first match.
    fn find(&mut self) {
        self.matches.clear();
        self.current = 0;
        if self.query.is_empty() {
            return;
        }
        let lower = |s: &str| -> Vec<char> {
            s.chars()
                .map(|c| c.to_lowercase().next().unwrap_or(c))
                .collect()
        };
        let needle = lower(&self.query);
        let mut found = Vec::new();
        for (i, line) in self.text().split('\n').enumerate() {
            let hay = lower(line);
            let mut at = 0;
            while at + needle.len() <= hay.len() {
                if hay[at..at + needle.len()] == needle[..] {
                    found.push((i, at, at + needle.len()));
                    at += needle.len();
                } else {
                    at += 1;
                }
            }
        }
        self.matches = found;
        self.reveal = true;
    }

    fn step(&mut self, forward: bool) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        self.current = if forward {
            (self.current + 1) % n
        } else {
            (self.current + n - 1) % n
        };
        self.reveal = true;
    }
}

/// What the results panel shows.
#[derive(Default)]
struct Built {
    /// The top of a table, which stays in place.
    sticky: Vec<Line<'static>>,
    /// Everything else, scrolled.
    body: Vec<Line<'static>>,
    /// The row each body line belongs to.
    row_at: Vec<Option<usize>>,
    /// Where each column of a table lies, in screen columns: from, to.
    cols: Vec<(usize, usize)>,
}

/// The stretch of screen columns of each column of a table, read off the rule
/// under its header, where `╪` marks the lines between columns.
fn column_ranges(rule: &Line<'static>) -> Vec<(usize, usize)> {
    let text: String = rule.spans.iter().map(|s| s.content.as_ref()).collect();
    let mut out = Vec::new();
    let mut from = 0;
    let mut at = 0;
    for ch in text.chars() {
        if ch == '╪' {
            out.push((from, at));
            from = at + 1;
        }
        at += UnicodeWidthChar::width(ch).unwrap_or(0);
    }
    out.push((from, at));
    out
}

/// Gives the characters of `line` between screen columns `from` and `to` the
/// `style`, on top of what they have.
fn patch_range(line: &mut Line<'static>, from: usize, to: usize, style: Style) {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut col = 0;
    for span in std::mem::take(&mut line.spans) {
        let mut text = String::new();
        let mut inside = false;
        let flush = |text: &mut String, inside: bool, out: &mut Vec<Span<'static>>| {
            if !text.is_empty() {
                let base = span.style;
                let style = if inside { base.patch(style) } else { base };
                out.push(Span::styled(std::mem::take(text), style));
            }
        };
        for ch in span.content.chars() {
            let now = col >= from && col < to;
            if now != inside {
                flush(&mut text, inside, &mut out);
            }
            inside = now;
            text.push(ch);
            col += UnicodeWidthChar::width(ch).unwrap_or(0);
        }
        flush(&mut text, inside, &mut out);
    }
    line.spans = out;
}

/// Drops the first and last character of a table line: the outer border.
fn trim_edges(line: &mut Line<'static>) {
    if let Some(first) = line.spans.first_mut() {
        let mut chars = first.content.chars();
        chars.next();
        first.content = chars.as_str().to_string().into();
    }
    if let Some(last) = line.spans.last_mut() {
        let mut text = last.content.to_string();
        text.pop();
        last.content = text.into();
    }
}

impl Built {
    fn plain(&mut self, lines: Vec<Line<'static>>) {
        self.row_at.extend(lines.iter().map(|_| None));
        self.body.extend(lines);
    }

    /// A boxed table: the header down to its rule, then the rows without the rules
    /// between them, and no bottom border.
    fn table(&mut self, lines: Vec<Line<'static>>) {
        let starts = |l: &Line, c: char| l.spans.first().is_some_and(|s| s.content.starts_with(c));
        let mut row = 0;
        let mut header = true;
        for mut line in lines {
            if header {
                let rule = starts(&line, '╞');
                header = !rule;
                // The frame around the table goes; the lines inside stay.
                if !starts(&line, '┌') {
                    trim_edges(&mut line);
                    if rule {
                        self.cols = column_ranges(&line);
                    }
                    self.sticky.push(line);
                }
            } else if starts(&line, '├') {
                row += 1;
            } else if !starts(&line, '└') {
                trim_edges(&mut line);
                self.row_at.push(Some(row));
                self.body.push(line);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    /// Panel 1.
    Editor,
    /// Panel 2.
    Results,
    /// Panel 3: the commands, run with a backslash.
    Console,
}

/// A command that was run in the console.
struct ConsoleEntry {
    /// `YYYY-MM-DD HH:MM`, local time.
    when: String,
    command: String,
    /// A `\\` command, not a statement.
    is_command: bool,
    /// What a command printed, shown under it.
    output: Vec<Line<'static>>,
}

/// Commands kept in the console.
const CONSOLE_KEPT: usize = 500;
/// Width of the panel that has the focus, and of the other, in percent of
/// the top row; with neither focused they split it evenly.
const ACTIVE_SHARE: u16 = 70;
const IDLE_SHARE: u16 = 30;

/// Whether the text is a command, run in the console, and not a statement.
fn is_command(text: &str) -> bool {
    text.trim_start().starts_with('\\')
}

/// Suggestions below the editor's cursor.
struct Menu {
    items: Vec<Candidate>,
    selected: usize,
    /// Byte offset in the buffer where the completed fragment starts.
    start: usize,
}

/// The terminal in full-screen mode; restored on drop.
struct Screen {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

fn enter() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    // Clicks (with SGR coordinates); the wheel is reported but ignored. Tracking every pointer
    // move would flood the shell with events it has no use for.
    print!("\x1b[?1000h\x1b[?1006h");
    // Where the terminal can tell Cmd+C from Ctrl+C, it says so.
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    io::stdout().flush()
}

fn leave() {
    print!("\x1b[?1006l\x1b[?1000l");
    let _ = execute!(
        io::stdout(),
        PopKeyboardEnhancementFlags,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
}

impl Screen {
    fn new() -> io::Result<Self> {
        enter()?;
        let terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        Ok(Self { terminal })
    }

    /// Runs `f` on the plain terminal, for programs that draw on their own.
    fn suspended<T>(&mut self, f: impl FnOnce() -> T) -> T {
        leave();
        let result = f();
        let _ = enter();
        let _ = self.terminal.clear();
        result
    }

    /// Hands the cleared screen to code that draws inline (the connect wizard,
    /// the safeguard modals), then takes it back.
    fn inline<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let _ = execute!(io::stdout(), Clear(ClearType::All), MoveTo(0, 0), Show);
        let result = f();
        let _ = enable_raw_mode();
        let _ = self.terminal.clear();
        result
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        leave();
    }
}

/// Runs the interactive shell until the user quits. Returns the process exit code.
pub fn run(session: Session) -> i32 {
    interrupt::install();
    let mut screen = match Screen::new() {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "{}",
                tui::error_line(format!("cannot start the shell: {e}"), true)
            );
            return 1;
        }
    };
    let mut app = App::new(session);
    match app.event_loop(&mut screen) {
        Ok(()) => 0,
        Err(e) => {
            drop(screen);
            eprintln!("{}", tui::error_line(e, tui::use_color()));
            1
        }
    }
}

struct App {
    session: Session,
    /// One group per statement run; `shown` is the one on screen.
    results: Vec<Group>,
    shown: usize,
    input: Buffer,
    history: InputHistory,
    menu: Option<Menu>,
    focus: Focus,
    wrapped: bool,
    running: bool,
    /// The query panel takes the whole screen.
    modal: bool,
    /// Asked whether to quit, after a first Ctrl-C.
    confirm_quit: bool,
    /// First visible line of the results, and first visible cell.
    scroll: usize,
    left: usize,
    /// Measured by the last draw.
    view_h: usize,
    view_w: usize,
    total: usize,
    content_w: usize,
    editor_left: usize,
    editor_top: usize,
    /// Where the panels were drawn, for mouse clicks.
    editor_area: Rect,
    results_area: Rect,
    /// The row under the pointer or the keyboard, and what the last draw knows
    /// of the rows on screen: the row each body line belongs to, and where the
    /// body starts.
    hover: Option<usize>,
    /// The column of the selected cell, and where the columns lie.
    cell: usize,
    cols: Vec<(usize, usize)>,
    /// A cell opened to be read in full.
    view: Option<CellView>,
    row_at: Vec<Option<usize>>,
    body_y: u16,
    /// Shown in the footer until the next key.
    notice: Option<String>,
    /// A page is being read; nothing else may start meanwhile.
    loading: bool,
    /// Commands run in this session, oldest first.
    console: Vec<ConsoleEntry>,
    console_area: Rect,
    /// What the console panel keeps while the editor's state is in `input`
    /// and the rest, and the other way round while a console key is handled.
    console_input: Buffer,
    console_history: InputHistory,
    console_undo: Vec<(String, usize)>,
    console_redo: Vec<(String, usize)>,
    console_typing: bool,
    console_left: usize,
    /// Lines the console is scrolled up from its newest.
    console_scroll: usize,
    /// What is being run is a command: its output goes to the console.
    to_console: bool,
    /// Width of the line numbers beside the query, with their space.
    gutter_w: u16,
    /// For Ctrl+Z / Ctrl+Y: text and cursor before each edit.
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// The last key typed a character, so the next one joins the same edit.
    typing: bool,
}

impl App {
    fn new(session: Session) -> Self {
        Self {
            session,
            results: Vec::new(),
            shown: 0,
            input: Buffer::default(),
            history: InputHistory::load_where(paths::history_file(), |e| !is_command(e)),
            menu: None,
            focus: Focus::Editor,
            // `w` wraps wide tables to the panel.
            wrapped: false,
            running: false,
            modal: false,
            confirm_quit: false,
            scroll: 0,
            left: 0,
            view_h: 0,
            view_w: 0,
            total: 0,
            content_w: 0,
            editor_left: 0,
            editor_top: 0,
            editor_area: Rect::default(),
            results_area: Rect::default(),
            hover: None,
            cell: 0,
            cols: Vec::new(),
            view: None,
            row_at: Vec::new(),
            body_y: 0,
            notice: None,
            loading: false,
            console: Vec::new(),
            console_area: Rect::default(),
            console_input: Buffer::default(),
            console_history: InputHistory::load_where(paths::history_file(), is_command),
            console_undo: Vec::new(),
            console_redo: Vec::new(),
            console_typing: false,
            console_left: 0,
            console_scroll: 0,
            to_console: false,
            gutter_w: 3,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
        }
    }

    fn server(&self) -> Server {
        *self.session.dialect().read().unwrap()
    }

    fn event_loop(&mut self, screen: &mut Screen) -> io::Result<()> {
        loop {
            screen.terminal.draw(|f| self.draw(f))?;
            let quit = match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(screen, key),
                Event::Paste(text) => {
                    self.focus = Focus::Editor;
                    self.input
                        .insert(&text.replace('\r', "").replace('\t', "    "));
                    self.menu = None;
                    false
                }
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    self.click(Position::new(m.column, m.row));
                    false
                }
                _ => false,
            };
            if quit {
                return Ok(());
            }
        }
    }

    /// A left click: focuses the panel under it, and selects the row or log there.
    fn click(&mut self, at: Position) {
        if self.view.is_some() {
            return;
        }
        if self.console_area.contains(at) {
            self.focus = Focus::Console;
            self.menu = None;
        } else if self.editor_area.contains(at) {
            self.focus = Focus::Editor;
        } else if self.results_area.contains(at) {
            self.focus = Focus::Results;
            self.menu = None;
            if let Some(row) = self.row_under(at.y) {
                self.select_row(row as isize);
            }
        }
    }

    // ---- results pane ----

    /// Starts the result of a statement and shows it from the top.
    fn begin(&mut self, sql: String) {
        self.results.push(Group {
            sql,
            entries: Vec::new(),
        });
        if self.results.len() > KEPT {
            self.results.remove(0);
        }
        self.show(self.results.len() - 1);
    }

    fn show(&mut self, index: usize) {
        self.shown = index.min(self.results.len().saturating_sub(1));
        self.scroll = 0;
        self.left = 0;
        self.hover = None;
        self.cell = 0;
    }

    /// Adds to the newest result.
    fn push(&mut self, entry: Entry) {
        if self.to_console {
            let lines = match entry {
                Entry::Text(t) => ansi::parse(&t),
                Entry::Table { text, .. } => ansi::parse(&text),
                Entry::Status(s) => vec![Line::styled(s, Style::default().fg(Color::DarkGray))],
                Entry::Error(e) => vec![Line::styled(
                    format!("⚠ Error: {e}"),
                    Style::default().fg(Color::Red),
                )],
            };
            if let Some(last) = self.console.last_mut() {
                last.output.extend(lines);
            }
            return;
        }
        if self.results.is_empty() {
            self.begin(String::new());
        }
        if let Some(group) = self.results.last_mut() {
            group.entries.push(entry);
        }
        self.shown = self.results.len() - 1;
    }

    /// The result on screen as lines: the header of a table stays apart so it
    /// can stay put, and the body is compact, one block of lines per row.
    fn build(&self, width: usize) -> Built {
        let mut built = Built::default();
        let Some(group) = self.results.get(self.shown) else {
            return built;
        };
        for entry in &group.entries {
            match entry {
                Entry::Text(t) => built.plain(ansi::parse(t)),
                Entry::Table { text, page, set } => {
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
                    let _ = page;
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

    fn current_page(&self) -> Option<&ResultPage> {
        self.results
            .get(self.shown)?
            .entries
            .iter()
            .find_map(|e| match e {
                Entry::Table { page: Some(p), .. } => Some(p.as_ref()),
                _ => None,
            })
    }

    /// The rows of the result on screen.
    fn current_set(&self) -> Option<&ResultSet> {
        self.results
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

    /// The row drawn under the screen row `y`.
    fn row_under(&self, y: u16) -> Option<usize> {
        let line = (y.checked_sub(self.body_y)? as usize) + self.scroll;
        self.row_at.get(line).copied().flatten()
    }

    /// Copies the selected row (or, with `all`, every row) as JSON.
    fn copy_json(&mut self, all: bool) {
        let Some(set) = self.current_set() else {
            self.notice = Some("Nothing to copy: the result has no rows".into());
            return;
        };
        let (text, what) = if all {
            (
                render_to_string(set, Format::Json),
                format!("all {} rows", set.rows.len()),
            )
        } else {
            let Some(row) = self.hover else {
                self.notice = Some("Select a row first: hover it or use Up/Down".into());
                return;
            };
            (
                row_json(set, row).unwrap_or_default(),
                format!("row {}", row + 1),
            )
        };
        clipboard::copy(&text);
        self.notice = Some(format!("Copied {what} as JSON"));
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

    /// Opens the selected cell in a modal.
    fn open_cell(&mut self) {
        let (Some(set), Some(row)) = (self.current_set(), self.hover) else {
            return;
        };
        let col = self.cell.min(set.columns.len().saturating_sub(1));
        let Some(text) = cell_text(set, row, col) else {
            return;
        };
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
        self.view = Some(CellView {
            title,
            show_pretty: text.pretty.is_some(),
            raw: text.raw,
            pretty: text.pretty,
            scroll: 0,
            query: String::new(),
            typing: false,
            matches: Vec::new(),
            current: 0,
            reveal: false,
            height: 10,
        });
    }

    fn on_cell_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(v) = self.view.as_mut() else { return };
        if v.typing {
            match key.code {
                KeyCode::Esc => {
                    v.typing = false;
                    v.query.clear();
                    v.find();
                }
                KeyCode::Enter => v.typing = false,
                KeyCode::Backspace => {
                    v.query.pop();
                    v.find();
                }
                KeyCode::Char(c) if !ctrl => {
                    v.query.push(c);
                    v.find();
                }
                _ => {}
            }
            return;
        }
        let page = v.height.saturating_sub(1).max(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if v.query.is_empty() {
                    self.view = None;
                } else {
                    v.query.clear();
                    v.find();
                }
            }
            KeyCode::Tab | KeyCode::Char('p') if v.pretty.is_some() => {
                v.show_pretty = !v.show_pretty;
                v.scroll = 0;
                v.find();
            }
            KeyCode::Char('/') => v.typing = true,
            KeyCode::Char('f') if ctrl => v.typing = true,
            KeyCode::Char('n') => v.step(true),
            KeyCode::Char('N') => v.step(false),
            KeyCode::Up | KeyCode::Char('k') => v.scroll = v.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => v.scroll += 1,
            KeyCode::PageUp => v.scroll = v.scroll.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char(' ') => v.scroll += page,
            KeyCode::Char('g') | KeyCode::Home => v.scroll = 0,
            KeyCode::Char('G') | KeyCode::End => v.scroll = usize::MAX / 2,
            KeyCode::Char('c' | 'y') => {
                clipboard::copy(v.text());
                self.notice = Some("Copied the cell".into());
            }
            _ => {}
        }
    }

    fn draw_cell(&mut self, f: &mut Frame) {
        let Some(v) = self.view.as_mut() else { return };
        let screen = f.area();
        let width = (screen.width * 9 / 10).max(20).min(screen.width);
        let height = (screen.height * 9 / 10).max(6).min(screen.height);
        let rect = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let mode = match (&v.pretty, v.show_pretty) {
            (Some(_), true) => " · JSON pretty (Tab: raw)",
            (Some(_), false) => " · JSON raw (Tab: pretty)",
            _ => "",
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(format!(" {}{mode} ", v.title));
        let inner = block.inner(rect);
        f.render_widget(ClearWidget, rect);
        f.render_widget(block, rect);
        if inner.height < 2 {
            return;
        }
        let text_h = inner.height as usize - 1;
        let lines = v.wrapped(inner.width as usize);
        v.height = text_h;
        if v.reveal {
            v.reveal = false;
            if let Some(&(li, cs, _)) = v.matches.get(v.current)
                && let Some(at) = lines
                    .iter()
                    .position(|&(l, a, b)| l == li && cs >= a && (cs < b || (a == b && cs == a)))
                    .or_else(|| lines.iter().position(|&(l, _, _)| l == li))
                && (at < v.scroll || at >= v.scroll + text_h)
            {
                v.scroll = at.saturating_sub(text_h / 2);
            }
        }
        v.scroll = v.scroll.min(lines.len().saturating_sub(text_h));

        let source: Vec<Vec<char>> = v.text().split('\n').map(|l| l.chars().collect()).collect();
        let base: Vec<Vec<Style>> = if v.pretty.is_some() {
            source.iter().map(|l| json_styles(l)).collect()
        } else {
            Vec::new()
        };
        let found = Style::default().bg(Color::Yellow).fg(Color::Black);
        let here = Style::default().bg(Color::Cyan).fg(Color::Black);
        let shown: Vec<Line> = lines
            .iter()
            .skip(v.scroll)
            .take(text_h)
            .map(|&(li, a, b)| {
                let mut spans: Vec<Span> = Vec::new();
                let mut run = String::new();
                let mut run_style = Style::default();
                for (k, ch) in source[li][a..b].iter().enumerate() {
                    let at = a + k;
                    let style = v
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
                            |(m, _)| if m == v.current { here } else { found },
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
        let dim = Style::default().fg(Color::DarkGray);
        let bar = if v.typing || !v.query.is_empty() {
            let count = if v.matches.is_empty() {
                "no match".to_string()
            } else {
                format!("{}/{}", v.current + 1, v.matches.len())
            };
            let cursor = if v.typing { "▏" } else { "" };
            Line::from(vec![
                Span::styled("/", Style::default().fg(Color::Cyan)),
                Span::raw(format!("{}{cursor}", v.query)),
                Span::styled(format!("  {count}"), dim),
            ])
        } else {
            Line::styled("/ find · n/N next/previous · c copy · Esc close", dim)
        };
        f.render_widget(
            Paragraph::new(bar),
            Rect::new(inner.x, inner.y + text_h as u16, inner.width, 1),
        );
    }

    fn max_scroll(&self) -> usize {
        self.total.saturating_sub(self.view_h)
    }

    fn scroll_by(&mut self, delta: isize) {
        let max = self.max_scroll();
        self.scroll = self.scroll.saturating_add_signed(delta).min(max);
    }

    fn scroll_left(&mut self, delta: isize) {
        let max = self.content_w.saturating_sub(self.view_w);
        self.left = self.left.saturating_add_signed(delta).min(max);
    }

    // ---- drawing ----

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(area);
        self.draw_header(f, header);
        self.results_area = Rect::default();
        self.console_area = Rect::default();
        self.editor_area = body;
        if self.modal {
            self.draw_editor(f, body);
            self.draw_editor_menu(f, body);
        } else {
            let percent = match self.focus {
                Focus::Results => EDITOR_SHARE_RESULTS,
                Focus::Editor | Focus::Console => EDITOR_SHARE,
            };
            let share = (body.height * percent / 100)
                .max(3)
                .min(body.height.saturating_sub(3));
            let [top, results] =
                Layout::vertical([Constraint::Length(share), Constraint::Min(1)]).areas(body);
            let editor_share = match self.focus {
                Focus::Editor => ACTIVE_SHARE,
                Focus::Console => IDLE_SHARE,
                Focus::Results => 50,
            };
            let [editor, console] = Layout::horizontal([
                Constraint::Percentage(editor_share),
                Constraint::Percentage(100 - editor_share),
            ])
            .areas(top);
            self.editor_area = editor;
            self.console_area = console;
            self.results_area = results;
            self.draw_results(f, results);
            self.draw_console(f, console);
            self.draw_editor(f, editor);
            if self.focus == Focus::Console {
                self.draw_console_menu(f);
            } else {
                self.draw_editor_menu(f, editor);
            }
        }
        self.draw_footer(f, footer);
        self.draw_cell(f);
        if self.confirm_quit {
            self.draw_quit(f);
        }
    }

    fn draw_quit(&self, f: &mut Frame) {
        let screen = f.area();
        let width = 46.min(screen.width);
        let height = 7.min(screen.height);
        let rect = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let dim = Style::default().fg(Color::DarkGray);
        let lines = vec![
            Line::from("Close dato and disconnect?")
                .style(Style::default().add_modifier(Modifier::BOLD)),
            Line::default(),
            Line::from("Enter  close and disconnect"),
            Line::from("Esc    keep working"),
            Line::styled("Ctrl-C force quit, dropping the connection", dim),
        ];
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow))
            .title(" Quit ");
        f.render_widget(ClearWidget, rect);
        f.render_widget(Paragraph::new(lines).block(block), rect);
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let info: PromptInfo = self.session.prompt_info();
        let text = tui::prompt_left(&info);
        let line = ansi::parse(&text).into_iter().next().unwrap_or_default();
        f.render_widget(Paragraph::new(line), area);
    }

    fn panel(&self, title: String, focused: bool) -> Block<'static> {
        let border = if focused {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        Block::default()
            .borders(Borders::ALL)
            .border_style(border)
            .title(title)
    }

    fn draw_results(&mut self, f: &mut Frame, area: Rect) {
        let mut title = " [2] Results".to_string();
        if !self.results.is_empty() {
            title += &format!(" {}/{}", self.shown + 1, self.results.len());
            let sql = self.results[self.shown].sql.lines().next().unwrap_or("");
            let room = (area.width as usize).saturating_sub(title.len() + 30);
            if !sql.is_empty() && room > 8 {
                let cut: String = sql.chars().take(room).collect();
                let dots = if cut.len() < sql.len() { "…" } else { "" };
                title += &format!(" · {cut}{dots}");
            }
        }
        let outer = self.panel(String::new(), self.focus == Focus::Results);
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
        if self.loading {
            title += " · ⟳ Loading page...";
        } else if let Some(p) = self.current_page().filter(|p| p.is_partial()) {
            title += &format!(" · {} (row_limit {})", p.summary(), p.limit);
        }
        if let Some(rows) = rows {
            self.hover = self.hover.filter(|h| *h < rows);
            if self.focus == Focus::Results && self.hover.is_none() {
                self.hover = Some(0);
            }
            let at = self.hover.map_or(String::new(), |h| format!("{}/", h + 1));
            title += &format!(" · row {at}{rows}");
        } else {
            self.hover = None;
        }
        if let Some(group) = self.results.get(self.shown) {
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
                    && self.focus == Focus::Results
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

    /// The commands run so far, the newest next to the input line at the bottom.
    fn draw_console(&mut self, f: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let outer = self.panel(" [3] Console ".into(), self.focus == Focus::Console);
        let inner = outer.inner(area);
        f.render_widget(outer, area);
        if inner.height == 0 {
            return;
        }
        let width = inner.width as usize;
        let history_h = inner.height as usize - 1;
        let stamp = "0000-00-00 00:00".len();
        let with_time = width > stamp + 3 + 4;
        let mut all: Vec<Line> = Vec::new();
        for entry in &self.console {
            let mut spans = Vec::new();
            if with_time {
                spans.push(Span::styled(entry.when.clone(), dim));
                spans.push(Span::styled(" │ ", dim));
            }
            let one_line = entry
                .command
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let style = if entry.is_command {
                Style::default().fg(Color::Cyan)
            } else {
                Style::default()
            };
            spans.push(Span::styled(one_line, style));
            all.push(Line::from(spans));
            all.extend(entry.output.iter().cloned());
        }
        let max_up = all.len().saturating_sub(history_h);
        self.console_scroll = self.console_scroll.min(max_up);
        let end = all.len() - self.console_scroll;
        let shown: Vec<Line> = all[end.saturating_sub(history_h)..end].to_vec();
        let count = shown.len();
        f.render_widget(
            Paragraph::new(shown),
            Rect::new(
                inner.x,
                inner.y + (history_h - count) as u16,
                inner.width,
                count as u16,
            ),
        );

        let prompt = 2u16.min(inner.width);
        let line = Rect::new(
            inner.x + prompt,
            inner.y + inner.height - 1,
            inner.width - prompt,
            1,
        );
        f.render_widget(
            Paragraph::new(Line::styled("> ", dim)),
            Rect::new(inner.x, line.y, prompt, 1),
        );
        let (_, col) = self.console_input.position();
        let room = line.width as usize;
        if col < self.console_left {
            self.console_left = col;
        } else if room > 0 && col >= self.console_left + room {
            self.console_left = col + 1 - room;
        }
        f.render_widget(
            Paragraph::new(self.console_input.text().to_string())
                .scroll((0, self.console_left as u16)),
            line,
        );
        if self.focus == Focus::Console {
            f.set_cursor_position(Position::new(
                line.x + (col - self.console_left) as u16,
                line.y,
            ));
        }
    }

    fn draw_editor(&mut self, f: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let title = if self.modal {
            " [1] Editor · full screen (F2 to close) "
        } else {
            " [1] Editor "
        };
        let outer = self.panel(title.to_string(), self.focus == Focus::Editor);
        let inner = outer.inner(area);
        f.render_widget(outer, area);
        let digits = self
            .input
            .text()
            .matches('\n')
            .count()
            .saturating_add(1)
            .to_string()
            .len();
        self.gutter_w = (digits.max(2) + 1) as u16;
        let [gutter, text] =
            Layout::horizontal([Constraint::Length(self.gutter_w), Constraint::Min(1)])
                .areas(inner);

        let (row, col) = self.input.position();
        let height = inner.height as usize;
        if row < self.editor_top {
            self.editor_top = row;
        } else if row >= self.editor_top + height {
            self.editor_top = row + 1 - height;
        }
        let width = text.width as usize;
        if col < self.editor_left {
            self.editor_left = col;
        } else if col >= self.editor_left + width {
            self.editor_left = col + 1 - width;
        }

        let lines: Vec<Line> = highlight(self.input.text(), self.server())
            .into_iter()
            .skip(self.editor_top)
            .take(height)
            .collect();
        let numbers: usize = (self.gutter_w - 1) as usize;
        let marks: Vec<Line> = (0..lines.len())
            .map(|i| Line::styled(format!("{:>numbers$} ", self.editor_top + i + 1), dim))
            .collect();
        f.render_widget(Paragraph::new(marks), gutter);
        f.render_widget(
            Paragraph::new(lines).scroll((0, self.editor_left as u16)),
            text,
        );

        if self.focus == Focus::Editor {
            f.set_cursor_position(Position::new(
                text.x + (col - self.editor_left) as u16,
                text.y + (row - self.editor_top) as u16,
            ));
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let text = if let Some(notice) = &self.notice {
            notice.clone()
        } else if self.view.is_some() {
            "Cell · Esc close · Tab JSON pretty/raw · / find · n/N next/previous · ↑/↓ PgUp/PgDn scroll · c copy".to_string()
        } else if self.running {
            "Running... Ctrl-C to cancel".to_string()
        } else if self.focus == Focus::Results {
            let wrap = if self.wrapped { "w unwrap" } else { "w wrap" };
            format!(
                "[2] Results · ↑/↓ row · ←/→ cell · Enter open cell · c copy row as JSON · C copy all · [ ] result · {wrap} · Ctrl+←/→ page · [1] editor · [3] console"
            )
        } else if self.focus == Focus::Console {
            "[3] Console · Enter run command · ↑/↓ history · Tab complete · PgUp/PgDn scroll · Ctrl-X clear · [1] editor · [2] results · Ctrl-C quit"
                .to_string()
        } else {
            "[1] Editor · Alt+Enter/F5 run · Ctrl+↑/↓ history · Ctrl-D delete line · Ctrl-X clear · Tab complete · F2 full screen · Ctrl-O $EDITOR · Alt+2 results · Alt+3 console · Ctrl-C quit".to_string()
        };
        f.render_widget(Paragraph::new(Line::styled(text, dim)), area);
    }

    /// Suggestions for the text at the cursor: under its line when there is
    /// room, above it otherwise.
    fn draw_editor_menu(&self, f: &mut Frame, editor: Rect) {
        let (row, _) = self.input.position();
        self.draw_menu(
            f,
            &self.input,
            editor.x + 1 + self.gutter_w,
            editor.y + 1 + (row - self.editor_top) as u16,
            self.editor_left,
        );
    }

    fn draw_console_menu(&self, f: &mut Frame) {
        let inner = Rect::new(
            self.console_area.x + 1,
            self.console_area.y + 1,
            self.console_area.width.saturating_sub(2),
            self.console_area.height.saturating_sub(2),
        );
        if inner.height == 0 {
            return;
        }
        self.draw_menu(
            f,
            &self.console_input,
            inner.x + 2,
            inner.y + inner.height - 1,
            self.console_left,
        );
    }

    /// The suggestions under the cursor line at `cursor_y`; `text_x` is the
    /// screen column of the text's first column, `left` how far it is scrolled.
    fn draw_menu(&self, f: &mut Frame, input: &Buffer, text_x: u16, cursor_y: u16, left: usize) {
        let Some(menu) = &self.menu else { return };
        let screen = f.area();
        let name_w = menu
            .items
            .iter()
            .map(|c| UnicodeWidthStr::width(c.value.as_str()))
            .max()
            .unwrap_or(0);
        let width = (name_w + 12).clamp(24, 60).min(screen.width as usize) as u16;
        let before = &input.text()[..input.cursor()];
        let line_from = before.rfind('\n').map_or(0, |i| i + 1);
        let start = menu.start.clamp(line_from, before.len());
        let start_col = UnicodeWidthStr::width(&before[line_from..start]);
        let x = (text_x + start_col as u16)
            .saturating_sub(left as u16)
            .min(screen.width.saturating_sub(width));

        let want = menu.items.len().min(MENU_ROWS) as u16 + 2;
        let below_room = screen.bottom().saturating_sub(cursor_y + 2);
        let rect = if below_room >= want.min(5) {
            Rect::new(x, cursor_y + 1, width, want.min(below_room))
        } else {
            let h = want.min(cursor_y.saturating_sub(screen.y + 1));
            Rect::new(x, cursor_y - h, width, h)
        };

        let dim = Style::default().fg(Color::DarkGray);
        let items: Vec<ListItem> = menu
            .items
            .iter()
            .map(|c| {
                let mut spans: Vec<Span> = c
                    .value
                    .chars()
                    .enumerate()
                    .map(|(i, ch)| {
                        let style = if c.matched.contains(&i) {
                            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                        } else {
                            Style::default()
                        };
                        Span::styled(ch.to_string(), style)
                    })
                    .collect();
                let pad = name_w.saturating_sub(c.value.chars().count()) + 2;
                spans.push(Span::raw(" ".repeat(pad)));
                spans.push(Span::styled(kind_label(c.kind), dim));
                ListItem::new(Line::from(spans))
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(menu.selected));
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).border_style(dim))
            .highlight_style(Style::default().bg(Color::Cyan).fg(Color::Black));
        f.render_widget(ClearWidget, rect);
        f.render_stateful_widget(list, rect, &mut state);
    }

    // ---- keys ----

    /// Returns whether to quit.
    fn on_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        self.notice = None;
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if self.confirm_quit {
            match key.code {
                _ if ctrl_c => {
                    // Second time: leave now, without closing the connection.
                    leave();
                    std::process::exit(130);
                }
                KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                    let _ = self.session.handle("\\disconnect");
                    return true;
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N') => self.confirm_quit = false,
                _ => {}
            }
            return false;
        }
        if self.view.is_some() && !ctrl_c {
            self.on_cell_key(key);
            return false;
        }
        if key.modifiers.contains(KeyModifiers::ALT)
            && let KeyCode::Char(c @ '1'..='3') = key.code
        {
            self.focus_panel(c);
            return false;
        }
        if ctrl_c {
            self.confirm_quit = true;
            self.menu = None;
            return false;
        }
        match self.focus {
            Focus::Editor => self.on_editor_key(screen, key),
            Focus::Results => self.on_results_key(screen, key),
            Focus::Console => self.on_console_key(screen, key),
        }
    }

    fn focus_panel(&mut self, digit: char) {
        self.menu = None;
        self.focus = match digit {
            '1' => Focus::Editor,
            '2' => Focus::Results,
            _ => Focus::Console,
        };
        if self.focus != Focus::Editor {
            self.modal = false;
        }
    }

    /// Exchanges the editor's state with the console's, so the editing keys,
    /// history and suggestions work on whichever panel has the focus.
    fn swap_console(&mut self) {
        std::mem::swap(&mut self.input, &mut self.console_input);
        std::mem::swap(&mut self.history, &mut self.console_history);
        std::mem::swap(&mut self.undo, &mut self.console_undo);
        std::mem::swap(&mut self.redo, &mut self.console_redo);
        std::mem::swap(&mut self.typing, &mut self.console_typing);
    }

    /// Whether `typed`, the fragment ending at `cursor`, is already a whole
    /// suggestion: the completer leaves those out, so ask it one character
    /// earlier.
    fn is_known_word(&self, text: &str, cursor: usize, typed: &str) -> bool {
        let Some((cut, _)) = text[..cursor].char_indices().next_back() else {
            return false;
        };
        let cache = self.session.schema();
        let cache = cache.read().unwrap();
        candidates(&cache, &text[..cut], cut)
            .1
            .iter()
            .any(|c| c.value == typed)
    }

    fn on_console_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // One line, run with Enter; the editor's own chords stay there.
            KeyCode::Enter if alt => return self.submit_console(screen),
            // With suggestions open Enter writes the highlighted one; it runs
            // the line when that is what is typed already.
            KeyCode::Enter => {
                if let Some(menu) = self.menu.take() {
                    let cursor = self.console_input.cursor();
                    let typed = &self.console_input.text()[menu.start.min(cursor)..cursor];
                    let exact = menu
                        .items
                        .get(menu.selected)
                        .is_some_and(|c| c.value == typed)
                        || self.is_known_word(self.console_input.text(), cursor, typed);
                    if !exact {
                        self.swap_console();
                        self.accept(menu);
                        self.swap_console();
                        return false;
                    }
                }
                return self.submit_console(screen);
            }
            KeyCode::PageUp => {
                self.console_scroll += self.console_area.height.saturating_sub(3).max(1) as usize;
                return false;
            }
            KeyCode::PageDown => {
                self.console_scroll = self
                    .console_scroll
                    .saturating_sub(self.console_area.height.saturating_sub(3).max(1) as usize);
                return false;
            }
            // Tab takes the suggestion too.
            KeyCode::Tab if self.menu.is_some() => {
                if let Some(menu) = self.menu.take() {
                    self.swap_console();
                    self.accept(menu);
                    self.swap_console();
                }
                return false;
            }
            KeyCode::F(2 | 5) => return false,
            KeyCode::Char('f' | 'o' | 'j') if ctrl => return false,
            KeyCode::Up | KeyCode::Down if self.menu.is_none() && !ctrl && !alt => {
                self.swap_console();
                self.recall(key.code == KeyCode::Up);
                self.swap_console();
                return false;
            }
            // Commands start with a backslash; no need to type it.
            KeyCode::Char(c)
                if !ctrl
                    && !alt
                    && c != '\\'
                    && c != '.'
                    && self.console_input.text().is_empty() =>
            {
                self.console_input.insert_char('\\');
            }
            _ => {}
        }
        self.swap_console();
        let quit = self.on_editor_key(screen, key);
        self.swap_console();
        quit
    }

    fn on_results_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let page = self.view_h.saturating_sub(1).max(1) as isize;
        if key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
        {
            match key.code {
                KeyCode::Left => self.turn(screen, false),
                KeyCode::Right => self.turn(screen, true),
                _ => {}
            }
            return false;
        }
        match key.code {
            KeyCode::Char(c @ '1'..='3') => self.focus_panel(c),
            KeyCode::Enter if self.has_rows() && self.hover.is_some() => self.open_cell(),
            KeyCode::Char('q' | 'i') | KeyCode::Esc | KeyCode::Enter => self.focus = Focus::Editor,
            KeyCode::Up | KeyCode::Char('k') if !self.row_at.is_empty() && self.has_rows() => {
                let at = self.hover.map_or(0, |h| h as isize - 1);
                self.select_row(at);
            }
            KeyCode::Down | KeyCode::Char('j') if self.has_rows() => {
                let at = self.hover.map_or(0, |h| h as isize + 1);
                self.select_row(at);
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::Char('c' | 'y') => self.copy_json(false),
            KeyCode::Char('C' | 'Y') => self.copy_json(true),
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
        false
    }

    fn on_editor_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = self.view_h.saturating_sub(1).max(1) as isize;
        // Edits are undone one run of typing at a time.
        let typed = matches!(key.code, KeyCode::Char(_)) && !ctrl && !alt;
        let moves = matches!(
            key.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Esc
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::F(_)
        ) || (ctrl
            && matches!(key.code, KeyCode::Char('a' | 'e' | 'z' | 'y' | 'f' | 'o')));
        if typed {
            if !self.typing {
                self.snapshot();
            }
        } else if !moves {
            self.snapshot();
        }
        self.typing = typed;
        match key.code {
            KeyCode::Char('z') if ctrl => self.undo_edit(),
            KeyCode::Char('y') if ctrl => self.redo_edit(),
            // Ctrl+D deletes the line, Ctrl+X the whole text; Ctrl+Z undoes both.
            KeyCode::Char('d') if ctrl => {
                self.input.delete_line();
                self.menu = None;
            }
            KeyCode::Char('x') if ctrl => {
                self.input.clear();
                self.menu = None;
                self.history.reset();
            }
            KeyCode::Char('l') if ctrl => {
                self.results.clear();
                self.shown = 0;
            }
            KeyCode::F(2) => self.modal = !self.modal,
            KeyCode::F(5) => return self.submit(screen),
            KeyCode::Char('f') if ctrl => self.modal = !self.modal,
            KeyCode::Char('o') if ctrl => self.open_external(screen),
            KeyCode::Char('j') if ctrl => self.newline(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('k') if ctrl => self.input.kill_to_end(),
            KeyCode::Char('u') if ctrl => self.input.kill_to_start(),
            KeyCode::Char('w') if ctrl => self.input.delete_word_left(),
            // History of statements run, on the keys an editor leaves free.
            KeyCode::Up if ctrl || alt => self.recall(true),
            KeyCode::Down if ctrl || alt => self.recall(false),
            KeyCode::Left if ctrl || alt => {
                self.input.word_left();
                self.menu = None;
            }
            KeyCode::Right if ctrl || alt => {
                self.input.word_right();
                self.menu = None;
            }
            KeyCode::Char('b') if alt => self.input.word_left(),
            KeyCode::Char('f') if alt => self.input.word_right(),
            // Enter is a line break, as in any editor; running is a chord.
            KeyCode::Enter if alt || ctrl => return self.submit(screen),
            KeyCode::Enter => {
                if let Some(menu) = self.menu.take() {
                    self.accept(menu);
                } else {
                    self.newline();
                }
            }
            KeyCode::Esc => {
                if self.menu.take().is_none() {
                    if self.modal {
                        self.modal = false;
                    } else {
                        self.focus = Focus::Results;
                    }
                }
            }
            KeyCode::Tab => match &mut self.menu {
                Some(m) => m.selected = (m.selected + 1) % m.items.len(),
                None => self.refresh_menu(None, true),
            },
            KeyCode::BackTab => {
                if let Some(m) = &mut self.menu {
                    m.selected = (m.selected + m.items.len() - 1) % m.items.len();
                }
            }
            KeyCode::Up => match &mut self.menu {
                Some(m) => m.selected = (m.selected + m.items.len() - 1) % m.items.len(),
                None => self.input.up(),
            },
            KeyCode::Down => match &mut self.menu {
                Some(m) => m.selected = (m.selected + 1) % m.items.len(),
                None => self.input.down(),
            },
            KeyCode::Left => {
                self.input.left();
                self.refresh_menu(None, false);
            }
            KeyCode::Right => {
                self.input.right();
                self.refresh_menu(None, false);
            }
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Backspace => {
                self.input.backspace();
                self.refresh_menu(None, false);
            }
            KeyCode::Delete => {
                self.input.delete();
                self.menu = None;
            }
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::PageDown => self.scroll_by(page),
            KeyCode::Char(c) if !ctrl && !alt => {
                self.history.reset();
                self.input.insert_char(c);
                self.refresh_menu(Some(c), false);
            }
            _ => {}
        }
        false
    }

    /// Remembers the text and cursor before an edit.
    fn snapshot(&mut self) {
        let state = (self.input.text().to_string(), self.input.cursor());
        if self.undo.last().is_some_and(|last| last.0 == state.0) {
            return;
        }
        self.undo.push(state);
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn undo_edit(&mut self) {
        if let Some((text, cursor)) = self.undo.pop() {
            self.redo
                .push((self.input.text().to_string(), self.input.cursor()));
            self.input.restore(&text, cursor);
            self.menu = None;
        }
    }

    fn redo_edit(&mut self) {
        if let Some((text, cursor)) = self.redo.pop() {
            self.undo
                .push((self.input.text().to_string(), self.input.cursor()));
            self.input.restore(&text, cursor);
            self.menu = None;
        }
    }

    /// A line break that keeps the indentation of the current line.
    fn newline(&mut self) {
        let before = &self.input.text()[..self.input.cursor()];
        let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
        let indent: String = line.chars().take_while(|c| *c == ' ').collect();
        self.input.insert(&format!("\n{indent}"));
        self.menu = None;
    }

    fn recall(&mut self, older: bool) {
        let found = if older {
            let current = self.input.text().to_string();
            self.history.previous(&current).map(str::to_string)
        } else {
            self.history.next().map(str::to_string)
        };
        if let Some(text) = found {
            self.input.set(&text);
        }
    }

    fn accept(&mut self, menu: Menu) {
        if let Some(c) = menu.items.get(menu.selected) {
            self.input.replace_to_cursor(menu.start, &c.value);
        }
    }

    /// Opens, refreshes or closes the suggestions for the text before the
    /// cursor. Typing opens them for names, `\\`, `.` and the like; a space,
    /// `@`, `/` and `-` only for the formats and file paths that follow.
    fn refresh_menu(&mut self, typed: Option<char>, forced: bool) {
        let opens = |c: char| c.is_alphanumeric() || "_$.\\ @/-".contains(c);
        if !forced && typed.is_some_and(|c| !opens(c)) {
            self.menu = None;
            return;
        }
        let (start, mut found) = {
            let cache = self.session.schema();
            let cache = cache.read().unwrap();
            candidates(&cache, self.input.text(), self.input.cursor())
        };
        // The editor suggests SQL and tables; the console, commands.
        let console = self.focus == Focus::Console;
        found.retain(|c| {
            matches!(
                c.kind,
                Kind::Command | Kind::Format | Kind::File | Kind::Folder | Kind::Database
            ) == console
                || (!console && c.kind == Kind::Database)
        });
        if !forced {
            if typed == Some(' ') {
                found.retain(|c| c.kind == Kind::Format);
            }
            if self.input.text()[..self.input.cursor()].ends_with(['@', '/', '-']) {
                found.retain(|c| matches!(c.kind, Kind::File | Kind::Folder));
            }
        }
        let typed = &self.input.text()[start.min(self.input.cursor())..self.input.cursor()];
        found.sort_by_key(|c| c.value != typed);
        self.menu = (!found.is_empty()).then_some(Menu {
            items: found,
            selected: 0,
            start,
        });
    }

    fn open_external(&mut self, screen: &mut Screen) {
        let current = self.input.text().to_string();
        match screen.suspended(|| external::edit(&current)) {
            Ok(text) => self.input.set(&text),
            Err(e) => self.push(Entry::Error(format!("cannot run editor: {e}"))),
        }
        self.menu = None;
    }

    // ---- running statements ----

    /// Runs the editor's statement. Returns whether to quit.
    fn submit(&mut self, screen: &mut Screen) -> bool {
        let text = self.input.text().to_string();
        self.menu = None;
        if text.trim().is_empty() {
            self.input.clear();
            return false;
        }
        if let Some(rest) = external::strip_edit_suffix(&text) {
            let rest = rest.trim_end().to_string();
            match screen.suspended(|| external::edit(&rest)) {
                Ok(edited) => self.input.set(&edited),
                Err(e) => self.push(Entry::Error(format!("cannot run editor: {e}"))),
            }
            return false;
        }
        // The statement stays in the panel to be edited and run again.
        let command = is_command(&text);
        self.run_text(screen, text, command)
    }

    /// Runs the console's command. Returns whether to quit.
    fn submit_console(&mut self, screen: &mut Screen) -> bool {
        let text = self.console_input.text().trim().to_string();
        self.menu = None;
        self.console_input.clear();
        self.console_history.reset();
        if text.is_empty() {
            return false;
        }
        // The words that are commands without a backslash.
        let text = match text.as_str() {
            "\\help" | "\\quit" | "\\exit" => text[1..].to_string(),
            _ if text.starts_with(['\\', '.']) => text,
            _ => format!("\\{text}"),
        };
        self.run_text(screen, text, true)
    }

    /// Runs a statement or command and shows what came back. Returns whether
    /// to quit.
    fn run_text(&mut self, screen: &mut Screen, text: String, command: bool) -> bool {
        if command {
            self.console_history.push(&text);
        } else {
            self.history.push(&text);
        }
        self.console.push(ConsoleEntry {
            when: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            command: text.clone(),
            is_command: command,
            output: Vec::new(),
        });
        self.console_scroll = 0;
        if self.console.len() > CONSOLE_KEPT {
            self.console.remove(0);
        }
        // A command shows in the console; only a statement starts a result.
        self.to_console = command;
        if !command {
            self.begin(text.clone());
        }
        self.modal = false;

        self.running = true;
        let _ = screen.terminal.draw(|f| self.draw(f));
        // Raw mode would turn Ctrl-C into a key nobody reads while the
        // statement runs; cooked mode delivers it as SIGINT.
        let _ = disable_raw_mode();
        let outputs = self.session.handle(&text);
        let _ = enable_raw_mode();
        while event::poll(Duration::ZERO).unwrap_or(false) {
            let _ = event::read();
        }
        self.running = false;
        // Look at what came back.
        self.focus = if command {
            Focus::Console
        } else {
            Focus::Results
        };
        let quit = self.apply(screen, outputs);
        self.to_console = false;
        quit
    }

    /// Shows what a statement produced. Returns whether to quit.
    fn apply(&mut self, screen: &mut Screen, outputs: Vec<Output>) -> bool {
        let mut quit = false;
        // The rows behind the tables, when they line up with them one to one.
        let tables = outputs
            .iter()
            .filter(|o| matches!(o, Output::Text(_) | Output::Page(_)))
            .count();
        let mut sets = self.session.take_sets().into_iter();
        let paired = |n: usize, sets: &mut std::vec::IntoIter<ResultSet>| {
            (sets.len() == n).then(|| sets.next()).flatten()
        };
        let mut left = tables;
        for output in outputs {
            match output {
                Output::Text(t) if is_boxed_table(&t) => {
                    let set = paired(left, &mut sets);
                    left = left.saturating_sub(1);
                    let text = set.as_ref().map_or(t, |s| stacked_table(s, true));
                    self.push(Entry::Table {
                        text,
                        page: None,
                        set,
                    })
                }
                Output::Text(t) => {
                    left = left.saturating_sub(1);
                    sets.next();
                    self.push(Entry::Text(t))
                }
                Output::Page(page) => {
                    let set = paired(left, &mut sets);
                    left = left.saturating_sub(1);
                    let text = match &set {
                        Some(s) if is_boxed_table(&page.text) => stacked_table(s, true),
                        _ => page.text.clone(),
                    };
                    self.push(Entry::Table {
                        text,
                        page: Some(page),
                        set,
                    })
                }
                Output::Status(s) => self.push(Entry::Status(s)),
                Output::Error(e) => self.push(Entry::Error(e)),
                Output::Disconnected(t) => {
                    self.push(Entry::Text(tui::disconnected_line(&t, true)));
                }
                Output::Reconnecting(t) => {
                    self.push(Entry::Text(tui::reconnecting_line(&t, true)));
                }
                Output::Recall(n) => self.recall_result(n),
                Output::ConnectWizard => self.connect(screen, None),
                Output::Connect(opts) => self.connect(screen, Some(*opts)),
                Output::Quit => quit = true,
            }
        }
        quit
    }

    /// Shows the `n`-th newest result that has a table.
    fn recall_result(&mut self, n: usize) {
        let found = self
            .results
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, g)| g.entries.iter().any(|e| matches!(e, Entry::Table { .. })))
            .nth(n.saturating_sub(1))
            .map(|(i, _)| i);
        match found {
            Some(i) => {
                self.show(i);
                self.focus = Focus::Results;
            }
            None => self.push(Entry::Error(format!("no result {n} back"))),
        }
    }

    fn connect(&mut self, screen: &mut Screen, opts: Option<crate::client::ConnectOptions>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let session = &mut self.session;
        screen.inline(|| tui::connect(session, opts, &mut out, &mut err));
        for bytes in [out, err] {
            let text = String::from_utf8_lossy(&bytes).trim_end().to_string();
            if !text.is_empty() {
                self.push(Entry::Text(text));
            }
        }
    }

    /// Reads the next (or previous) page of the limited result on screen. One
    /// request runs at a time: keys typed meanwhile are dropped, not queued.
    fn turn(&mut self, screen: &mut Screen, next: bool) {
        if self.loading {
            return;
        }
        let offset = match self.current_page().filter(|p| p.is_partial()) {
            None => {
                self.notice = Some("This result has a single page".into());
                return;
            }
            Some(p) if next && p.has_next() => p.offset + p.limit,
            Some(p) if !next && p.has_previous() => p.offset.saturating_sub(p.limit),
            Some(_) => {
                let which = if next { "last" } else { "first" };
                self.notice = Some(format!("Already on the {which} page"));
                return;
            }
        };
        self.loading = true;
        self.running = true;
        let _ = screen.terminal.draw(|f| self.draw(f));
        // As for a statement: cooked mode lets Ctrl-C interrupt the request.
        let _ = disable_raw_mode();
        let result = self.read_page(offset);
        let _ = enable_raw_mode();
        while event::poll(Duration::ZERO).unwrap_or(false) {
            let _ = event::read();
        }
        self.running = false;
        self.loading = false;
        match result {
            Ok(()) => {
                self.hover = None;
                self.scroll = 0;
                // The timing line belonged to the first page.
                if let Some(group) = self.results.get_mut(self.shown) {
                    group.entries.retain(|e| !matches!(e, Entry::Status(_)));
                }
            }
            Err(e) => self.push(Entry::Error(e)),
        }
    }

    fn read_page(&mut self, offset: u64) -> Result<(), String> {
        let Self {
            results,
            session,
            shown,
            ..
        } = self;
        let group = results.get_mut(*shown).ok_or("no result")?;
        let (text, page, set) = group
            .entries
            .iter_mut()
            .find_map(|e| match e {
                Entry::Table {
                    text,
                    page: Some(page),
                    set,
                } => Some((text, page, set)),
                _ => None,
            })
            .ok_or("no page")?;
        session.turn_page(page, offset)?;
        *set = session.take_sets().pop();
        *text = match set {
            Some(s) if is_boxed_table(&page.text) => stacked_table(s, true),
            _ => page.text.clone(),
        };
        Ok(())
    }
}

fn kind_label(kind: Kind) -> &'static str {
    kind.label()
}

/// `text` with SQL highlighting, one line per line break. Spaces show as `·`
/// and each line break as `↵`, both dimmed.
fn highlight(text: &str, server: Server) -> Vec<Line<'static>> {
    let faint = Style::default().fg(Color::DarkGray);
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    for (style, token) in spans_with(text, server) {
        let style = ansi::from_nu(&style);
        for (i, part) in token.split('\n').enumerate() {
            if i > 0 {
                lines
                    .last_mut()
                    .expect("one line at least")
                    .push(Span::styled("↵", faint));
                lines.push(Vec::new());
            }
            let line = lines.last_mut().expect("one line at least");
            let mut run = String::new();
            let mut spaces = String::new();
            for c in part.chars() {
                if c == ' ' {
                    if !run.is_empty() {
                        line.push(Span::styled(std::mem::take(&mut run), style));
                    }
                    spaces.push('·');
                } else {
                    if !spaces.is_empty() {
                        line.push(Span::styled(std::mem::take(&mut spaces), faint));
                    }
                    run.push(c);
                }
            }
            if !run.is_empty() {
                line.push(Span::styled(run, style));
            }
            if !spaces.is_empty() {
                line.push(Span::styled(spaces, faint));
            }
        }
    }
    lines.into_iter().map(Line::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_find_ignores_case_and_wraps_lines() {
        let mut v = CellView {
            title: String::new(),
            raw: "Alpha beta\nalpha".into(),
            pretty: None,
            show_pretty: false,
            scroll: 0,
            query: "ALPHA".into(),
            typing: false,
            matches: Vec::new(),
            current: 0,
            reveal: false,
            height: 5,
        };
        v.find();
        assert_eq!(v.matches, vec![(0, 0, 5), (1, 0, 5)]);
        v.step(true);
        assert_eq!(v.current, 1);
        v.step(true);
        assert_eq!(v.current, 0);
        assert_eq!(
            v.wrapped(4),
            vec![(0, 0, 4), (0, 4, 8), (0, 8, 10), (1, 0, 4), (1, 4, 5)]
        );
    }

    #[test]
    fn json_is_colored_by_token() {
        let line: Vec<char> = "  \"a\": [1, true, \"x\"]".chars().collect();
        let s = json_styles(&line);
        let at = |c: usize| s[c].fg;
        assert_eq!(at(2), Some(Color::LightBlue));
        assert_eq!(at(7), Some(Color::DarkGray));
        assert_eq!(at(8), Some(Color::Yellow));
        assert_eq!(at(11), Some(Color::Magenta));
        assert_eq!(at(18), Some(Color::Green));
    }

    #[test]
    fn columns_are_read_off_the_rule() {
        let rule = Line::from("═══╪═════╪══");
        assert_eq!(column_ranges(&rule), vec![(0, 3), (4, 9), (10, 12)]);
        let mut line = Line::from("ab│cd");
        patch_range(&mut line, 3, 5, Style::default().fg(Color::Red));
        assert_eq!(line.spans.len(), 2);
        assert_eq!(line.spans[1].content, "cd");
    }

    #[test]
    fn whitespace_is_visible() {
        let lines = highlight("select  1\nfrom t", Server::Sqlite);
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(text(&lines[0]), "select··1↵");
        assert_eq!(text(&lines[1]), "from·t");
    }
}
