use std::io::{self, Stdout, Write};
use std::time::Duration;

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear as ClearWidget, List, ListItem, ListState, Paragraph,
};
use ratatui::{Frame, Terminal};
use unicode_width::UnicodeWidthStr;

use super::ansi;
use super::buffer::Buffer;
use super::history::InputHistory;
use crate::dialect::Dialect;
use crate::editor::{Candidate, Kind, candidates, external, spans_with};
use crate::paging::ResultPage;
use crate::paths;
use crate::server::Server;
use crate::sql::is_complete_with;
use crate::tui::session::{Output, PromptInfo, Session};
use crate::tui::{self, interrupt};
use crate::ui::organisms::{is_boxed_table, wrap_table};

/// Entries kept in the results pane.
const KEPT: usize = 100;
/// Tallest the editor grows, in lines.
const EDITOR_LINES: usize = 8;
/// Most suggestions shown at once.
const MENU_ROWS: usize = 10;
/// Lines moved by the mouse wheel.
const WHEEL: usize = 3;
/// Cells moved by Left/Right in the results pane.
const H_STEP: usize = 8;

/// One thing in the results pane.
enum Entry {
    /// A statement as typed.
    Query(String),
    /// Text with color escapes.
    Text(String),
    /// A boxed table, which can be wrapped, and the page it belongs to.
    Table {
        text: String,
        page: Option<Box<ResultPage>>,
    },
    Status(String),
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Editor,
    Results,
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
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )
}

fn leave() {
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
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
    entries: Vec<Entry>,
    input: Buffer,
    history: InputHistory,
    menu: Option<Menu>,
    focus: Focus,
    wrapped: bool,
    running: bool,
    /// First visible line of the results, and first visible cell.
    scroll: usize,
    left: usize,
    /// Keep the newest output in view.
    follow: bool,
    /// Measured by the last draw.
    view_h: usize,
    view_w: usize,
    total: usize,
    content_w: usize,
    editor_left: usize,
    editor_top: usize,
    /// The line to scroll to once it is laid out.
    jump: Option<usize>,
}

impl App {
    fn new(session: Session) -> Self {
        Self {
            session,
            entries: Vec::new(),
            input: Buffer::default(),
            history: InputHistory::load(paths::history_file()),
            menu: None,
            focus: Focus::Editor,
            wrapped: false,
            running: false,
            scroll: 0,
            left: 0,
            follow: true,
            view_h: 0,
            view_w: 0,
            total: 0,
            content_w: 0,
            editor_left: 0,
            editor_top: 0,
            jump: None,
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
                Event::Mouse(m) => {
                    match m.kind {
                        MouseEventKind::ScrollUp => self.scroll_by(-(WHEEL as isize)),
                        MouseEventKind::ScrollDown => self.scroll_by(WHEEL as isize),
                        MouseEventKind::ScrollLeft => self.scroll_left(-(H_STEP as isize)),
                        MouseEventKind::ScrollRight => self.scroll_left(H_STEP as isize),
                        _ => {}
                    }
                    false
                }
                _ => false,
            };
            if quit {
                return Ok(());
            }
        }
    }

    // ---- results pane ----

    fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
        if self.entries.len() > KEPT {
            self.entries.remove(0);
        }
        self.follow = true;
    }

    fn lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<usize>) {
        let dim = Style::default().fg(Color::DarkGray);
        let server = self.server();
        let mut lines = Vec::new();
        let mut starts = Vec::new();
        for entry in &self.entries {
            starts.push(lines.len());
            match entry {
                Entry::Query(q) => {
                    for (i, mut l) in highlight(q, server).into_iter().enumerate() {
                        l.spans
                            .insert(0, Span::styled(if i == 0 { "▶ " } else { "↩ " }, dim));
                        lines.push(l);
                    }
                }
                Entry::Text(t) => lines.extend(ansi::parse(t)),
                Entry::Table { text, page } => {
                    let text = if self.wrapped {
                        wrap_table(text, width.saturating_sub(1)).unwrap_or_else(|| text.clone())
                    } else {
                        text.clone()
                    };
                    lines.extend(ansi::parse(&text));
                    if let Some(p) = page.as_ref().filter(|p| p.is_partial()) {
                        let note = format!("-- {} (row_limit {}) --", p.summary(), p.limit);
                        lines.push(Line::styled(note, dim));
                    }
                }
                Entry::Status(s) => {
                    lines.push(Line::styled(s.clone(), dim));
                    lines.push(Line::default());
                }
                Entry::Error(e) => {
                    let text = format!("⚠ Error: {e}");
                    lines.push(Line::styled(text, Style::default().fg(Color::Red)));
                    lines.push(Line::default());
                }
            }
        }
        (lines, starts)
    }

    fn max_scroll(&self) -> usize {
        self.total.saturating_sub(self.view_h)
    }

    fn scroll_by(&mut self, delta: isize) {
        let max = self.max_scroll();
        self.scroll = self.scroll.saturating_add_signed(delta).min(max);
        self.follow = self.scroll >= max;
    }

    fn scroll_left(&mut self, delta: isize) {
        let max = self.content_w.saturating_sub(self.view_w);
        self.left = self.left.saturating_add_signed(delta).min(max);
    }

    // ---- drawing ----

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let editor_lines = self.input.line_count().min(EDITOR_LINES);
        let [header, results, editor, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(editor_lines as u16 + 1),
            Constraint::Length(1),
        ])
        .areas(area);

        self.draw_header(f, header);
        self.draw_results(f, results);
        self.draw_editor(f, editor);
        self.draw_footer(f, footer);
        self.draw_menu(f, results, editor);
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let info: PromptInfo = self.session.prompt_info();
        let text = tui::prompt_left(&info);
        let line = ansi::parse(&text).into_iter().next().unwrap_or_default();
        f.render_widget(Paragraph::new(line), area);
    }

    fn draw_results(&mut self, f: &mut Frame, area: Rect) {
        let (lines, starts) = self.lines(area.width as usize);
        self.view_h = area.height as usize;
        self.view_w = area.width as usize;
        self.total = lines.len();
        self.content_w = lines.iter().map(Line::width).max().unwrap_or(0);
        if let Some(entry) = self.jump.take()
            && let Some(start) = starts.get(entry)
        {
            self.scroll = *start;
            self.follow = false;
        }
        let max = self.max_scroll();
        self.scroll = if self.follow {
            max
        } else {
            self.scroll.min(max)
        };
        self.left = self.left.min(self.content_w.saturating_sub(self.view_w));
        let visible: Vec<Line> = lines
            .into_iter()
            .skip(self.scroll)
            .take(self.view_h)
            .collect();
        f.render_widget(Paragraph::new(visible).scroll((0, self.left as u16)), area);
    }

    fn draw_editor(&mut self, f: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let block = Block::default().borders(Borders::TOP).border_style(dim);
        let title = if self.focus == Focus::Editor {
            " query "
        } else {
            " query (Esc/i to edit) "
        };
        f.render_widget(block.title(title), area);
        let inner = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(1),
        );
        let [gutter, text] =
            Layout::horizontal([Constraint::Length(2), Constraint::Min(1)]).areas(inner);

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
        let marks: Vec<Line> = (0..lines.len())
            .map(|i| {
                Line::styled(
                    if self.editor_top + i == 0 {
                        "▶ "
                    } else {
                        "↩ "
                    },
                    dim,
                )
            })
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
        let text = if self.running {
            "Running... Ctrl-C to cancel".to_string()
        } else if self.focus == Focus::Results {
            let wrap = if self.wrapped { "w unwrap" } else { "w wrap" };
            format!(
                "arrows/jk scroll · PgUp/PgDn · g/G · {wrap} · Alt+←/→ page · q/Esc/i back to the query"
            )
        } else {
            let pos = if self.total > self.view_h {
                let end = (self.scroll + self.view_h).min(self.total);
                format!(" · lines {}-{end} of {}", self.scroll + 1, self.total)
            } else {
                String::new()
            };
            format!(
                "Enter run · Ctrl-J newline · Tab complete · Ctrl-O editor · PgUp/PgDn scroll · Esc results · Ctrl-D quit{pos}"
            )
        };
        f.render_widget(Paragraph::new(Line::styled(text, dim)), area);
    }

    fn draw_menu(&self, f: &mut Frame, results: Rect, editor: Rect) {
        let Some(menu) = &self.menu else { return };
        let room = editor.y.saturating_sub(results.y);
        if room < 3 {
            return;
        }
        let rows = menu.items.len().min(MENU_ROWS).min(room as usize - 2);
        let name_w = menu
            .items
            .iter()
            .map(|c| UnicodeWidthStr::width(c.value.as_str()))
            .max()
            .unwrap_or(0);
        let width = (name_w + 12).clamp(24, 60).min(f.area().width as usize) as u16;
        let (row, col) = self.input.position();
        let _ = row;
        let (fragment, _) = self.input.text().split_at(self.input.cursor());
        let start_col = {
            let from = fragment.rfind('\n').map_or(0, |i| i + 1);
            let line_before = &fragment[from..];
            let start = menu.start.saturating_sub(from).min(line_before.len());
            UnicodeWidthStr::width(&line_before[..start])
        };
        let _ = col;
        let x = (2 + start_col).saturating_sub(self.editor_left) as u16;
        let x = x.min(f.area().width.saturating_sub(width));
        let height = rows as u16 + 2;
        let rect = Rect::new(x, editor.y.saturating_sub(height), width, height);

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
        match self.focus {
            Focus::Editor => self.on_editor_key(screen, key),
            Focus::Results => self.on_results_key(key),
        }
    }

    fn on_results_key(&mut self, key: KeyEvent) -> bool {
        let page = self.view_h.saturating_sub(1).max(1) as isize;
        if key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::Left => self.turn(false),
                KeyCode::Right => self.turn(true),
                _ => {}
            }
            return false;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.focus = Focus::Editor
            }
            KeyCode::Char('q' | 'i') | KeyCode::Esc | KeyCode::Enter => self.focus = Focus::Editor,
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::Left | KeyCode::Char('h') => self.scroll_left(-(H_STEP as isize)),
            KeyCode::Right | KeyCode::Char('l') => self.scroll_left(H_STEP as isize),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::Char('g') => self.scroll_by(-(self.total as isize)),
            KeyCode::Char('G') => self.scroll_by(self.total as isize),
            KeyCode::Home => self.left = 0,
            KeyCode::End => self.scroll_left(self.content_w as isize),
            KeyCode::Char('w') => self.wrapped = !self.wrapped,
            _ => {}
        }
        false
    }

    fn on_editor_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = self.view_h.saturating_sub(1).max(1) as isize;
        match key.code {
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    return true;
                }
                self.input.delete();
            }
            KeyCode::Char('c') if ctrl => {
                self.input.clear();
                self.menu = None;
                self.history.reset();
            }
            KeyCode::Char('l') if ctrl => {
                self.entries.clear();
                self.follow = true;
            }
            KeyCode::Char('o') if ctrl => self.open_external(screen),
            KeyCode::Char('j') if ctrl => self.newline(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('k') if ctrl => self.input.kill_to_end(),
            KeyCode::Char('u') if ctrl => self.input.kill_to_start(),
            KeyCode::Char('w') if ctrl => self.input.delete_word_left(),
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
            KeyCode::Enter if alt => return self.submit(screen),
            KeyCode::Enter => {
                if let Some(menu) = self.menu.take() {
                    self.accept(menu);
                } else if self.complete() {
                    return self.submit(screen);
                } else {
                    self.newline();
                }
            }
            KeyCode::Esc => {
                if self.menu.take().is_none() {
                    self.focus = Focus::Results;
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
                None if self.input.on_first_line() => self.recall(true),
                None => self.input.up(),
            },
            KeyCode::Down => match &mut self.menu {
                Some(m) => m.selected = (m.selected + 1) % m.items.len(),
                None if self.input.on_last_line() => self.recall(false),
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

    fn newline(&mut self) {
        self.input.insert_char('\n');
        self.menu = None;
    }

    /// Whether Enter submits: the statement is finished, or it is a command.
    fn complete(&self) -> bool {
        is_complete_with(self.input.text(), &self.server().lex_rules())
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
        if !forced {
            if typed == Some(' ') {
                found.retain(|c| c.kind == Kind::Format);
            }
            if self.input.text()[..self.input.cursor()].ends_with(['@', '/', '-']) {
                found.retain(|c| matches!(c.kind, Kind::File | Kind::Folder));
            }
        }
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

    /// Returns whether to quit.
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
        self.history.push(&text);
        self.input.clear();
        self.push(Entry::Query(text.clone()));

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
        self.apply(screen, outputs)
    }

    /// Shows what a statement produced. Returns whether to quit.
    fn apply(&mut self, screen: &mut Screen, outputs: Vec<Output>) -> bool {
        let mut quit = false;
        for output in outputs {
            match output {
                Output::Text(t) if is_boxed_table(&t) => self.push(Entry::Table {
                    text: t,
                    page: None,
                }),
                Output::Text(t) => self.push(Entry::Text(t)),
                Output::Page(page) => self.push(Entry::Table {
                    text: page.text.clone(),
                    page: Some(page),
                }),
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

    /// Scrolls to the `n`-th newest result.
    fn recall_result(&mut self, n: usize) {
        let found = self
            .entries
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, e)| matches!(e, Entry::Table { .. }))
            .nth(n.saturating_sub(1))
            .map(|(i, _)| i);
        match found {
            Some(i) => {
                self.jump = Some(i);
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

    /// Reads the next (or previous) page of the newest limited result.
    fn turn(&mut self, next: bool) {
        let Some(i) = self
            .entries
            .iter()
            .rposition(|e| matches!(e, Entry::Table { page: Some(p), .. } if p.is_partial()))
        else {
            return;
        };
        let Self {
            entries, session, ..
        } = self;
        let Entry::Table {
            text,
            page: Some(page),
        } = &mut entries[i]
        else {
            return;
        };
        let offset = match (next, page.has_next(), page.has_previous()) {
            (true, true, _) => page.offset + page.limit,
            (false, _, true) => page.offset.saturating_sub(page.limit),
            _ => return,
        };
        match session.turn_page(page, offset) {
            Ok(()) => *text = page.text.clone(),
            Err(e) => self.push(Entry::Error(e)),
        }
    }
}

fn kind_label(kind: Kind) -> &'static str {
    kind.label()
}

/// `text` with SQL highlighting, one line per line break.
fn highlight(text: &str, server: Server) -> Vec<Line<'static>> {
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    for (style, token) in spans_with(text, server) {
        let style = ansi::from_nu(&style);
        for (i, part) in token.split('\n').enumerate() {
            if i > 0 {
                lines.push(Vec::new());
            }
            if !part.is_empty() {
                lines
                    .last_mut()
                    .expect("one line at least")
                    .push(Span::styled(part.to_string(), style));
            }
        }
    }
    lines.into_iter().map(Line::from).collect()
}

#[allow(dead_code)]
fn _size() -> io::Result<(u16, u16)> {
    terminal::size()
}

#[allow(dead_code)]
fn _flush() {
    let _ = io::stdout().flush();
}
