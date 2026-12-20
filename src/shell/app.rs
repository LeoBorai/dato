use std::io::{self, Stdout};
use std::time::Duration;

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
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

/// Results kept, one per statement run.
const KEPT: usize = 100;
/// Share of the body the query panel takes while typing, in percent.
const EDITOR_SHARE: u16 = 30;
/// And while the results are focused, which gives them 80%.
const EDITOR_SHARE_RESULTS: u16 = 20;
/// Most suggestions shown at once.
const MENU_ROWS: usize = 10;
/// Lines moved by the mouse wheel.
const WHEEL: usize = 3;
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
}

impl App {
    fn new(session: Session) -> Self {
        Self {
            session,
            results: Vec::new(),
            shown: 0,
            input: Buffer::default(),
            history: InputHistory::load(paths::history_file()),
            menu: None,
            focus: Focus::Editor,
            // Wide tables fit the panel instead of running off its edge.
            wrapped: true,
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
                        MouseEventKind::Down(MouseButton::Left) => {
                            let at = Position::new(m.column, m.row);
                            if self.editor_area.contains(at) {
                                self.focus = Focus::Editor;
                            } else if self.results_area.contains(at) {
                                self.focus = Focus::Results;
                                self.menu = None;
                            }
                        }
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
    }

    /// Adds to the newest result.
    fn push(&mut self, entry: Entry) {
        if self.results.is_empty() {
            self.begin(String::new());
        }
        if let Some(group) = self.results.last_mut() {
            group.entries.push(entry);
        }
        self.shown = self.results.len() - 1;
    }

    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let dim = Style::default().fg(Color::DarkGray);
        let mut lines = Vec::new();
        let Some(group) = self.results.get(self.shown) else {
            return lines;
        };
        for entry in &group.entries {
            match entry {
                Entry::Text(t) => lines.extend(ansi::parse(t)),
                Entry::Table { text, page } => {
                    let text = if self.wrapped {
                        wrap_table(text, width).unwrap_or_else(|| text.clone())
                    } else {
                        text.clone()
                    };
                    lines.extend(ansi::parse(&text));
                    if let Some(p) = page.as_ref().filter(|p| p.is_partial()) {
                        let note = format!("-- {} (row_limit {}) --", p.summary(), p.limit);
                        lines.push(Line::styled(note, dim));
                    }
                }
                Entry::Status(s) => lines.push(Line::styled(s.clone(), dim)),
                Entry::Error(e) => {
                    let text = format!("⚠ Error: {e}");
                    lines.push(Line::styled(text, Style::default().fg(Color::Red)));
                }
            }
        }
        lines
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
        self.editor_area = body;
        if self.modal {
            self.draw_editor(f, body);
            self.draw_menu(f, body);
        } else {
            let percent = match self.focus {
                Focus::Editor => EDITOR_SHARE,
                Focus::Results => EDITOR_SHARE_RESULTS,
            };
            let share = (body.height * percent / 100)
                .max(3)
                .min(body.height.saturating_sub(3));
            let [editor, results] =
                Layout::vertical([Constraint::Length(share), Constraint::Min(1)]).areas(body);
            self.editor_area = editor;
            self.results_area = results;
            self.draw_results(f, results);
            self.draw_editor(f, editor);
            self.draw_menu(f, editor);
        }
        self.draw_footer(f, footer);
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
        let mut title = " Results".to_string();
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
        let lines = self.lines(inner.width as usize);
        self.view_h = inner.height as usize;
        self.view_w = inner.width as usize;
        self.total = lines.len();
        self.content_w = lines.iter().map(Line::width).max().unwrap_or(0);
        self.scroll = self.scroll.min(self.max_scroll());
        self.left = self.left.min(self.content_w.saturating_sub(self.view_w));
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
        let visible: Vec<Line> = lines
            .into_iter()
            .skip(self.scroll)
            .take(self.view_h)
            .collect();
        f.render_widget(Paragraph::new(visible).scroll((0, self.left as u16)), inner);
    }

    fn draw_editor(&mut self, f: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let title = if self.modal {
            " Command/Query · full screen (F2 to close) "
        } else {
            " Command/Query "
        };
        let outer = self.panel(title.to_string(), self.focus == Focus::Editor);
        let inner = outer.inner(area);
        f.render_widget(outer, area);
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
                "arrows/jk scroll · g/G · [ ] previous/next result · {wrap} · Alt+←/→ page · q/Esc/i back to the query"
            )
        } else {
            "Enter run · Ctrl-J newline · Tab complete · F2 full screen · Ctrl-O editor · Esc results · PgUp/PgDn scroll · Ctrl-D quit".to_string()
        };
        f.render_widget(Paragraph::new(Line::styled(text, dim)), area);
    }

    /// Suggestions for the text at the cursor: under its line when there is
    /// room, above it otherwise.
    fn draw_menu(&self, f: &mut Frame, editor: Rect) {
        let Some(menu) = &self.menu else { return };
        let screen = f.area();
        let name_w = menu
            .items
            .iter()
            .map(|c| UnicodeWidthStr::width(c.value.as_str()))
            .max()
            .unwrap_or(0);
        let width = (name_w + 12).clamp(24, 60).min(screen.width as usize) as u16;
        let (row, _) = self.input.position();
        let before = &self.input.text()[..self.input.cursor()];
        let line_from = before.rfind('\n').map_or(0, |i| i + 1);
        let start = menu.start.clamp(line_from, before.len());
        let start_col = UnicodeWidthStr::width(&before[line_from..start]);
        let x = (editor.x + 3 + start_col as u16)
            .saturating_sub(self.editor_left as u16)
            .min(screen.width.saturating_sub(width));

        let want = menu.items.len().min(MENU_ROWS) as u16 + 2;
        let cursor_y = editor.y + 1 + (row - self.editor_top) as u16;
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
        if ctrl_c {
            self.confirm_quit = true;
            self.menu = None;
            return false;
        }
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
        match key.code {
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    return true;
                }
                self.input.delete();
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
            KeyCode::Char('f') if ctrl => self.modal = !self.modal,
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
        // The statement stays in the panel to be edited and run again.
        self.begin(text.clone());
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
        self.focus = Focus::Results;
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

    /// Reads the next (or previous) page of the limited result on screen.
    fn turn(&mut self, next: bool) {
        let Self {
            results,
            session,
            shown,
            ..
        } = self;
        let Some(group) = results.get_mut(*shown) else {
            return;
        };
        let Some((text, page)) = group.entries.iter_mut().find_map(|e| match e {
            Entry::Table {
                text,
                page: Some(page),
            } if page.is_partial() => Some((text, page)),
            _ => None,
        }) else {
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
