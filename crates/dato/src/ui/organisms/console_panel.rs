//! Panel 3: the statements and commands run, with what the commands printed,
//! and a line to type commands on.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::server::Server;
use crate::tui::session::SchemaCache;
use crate::ui::atoms::{InputHistory, panel_block};
use crate::ui::molecules::{Edit, Scope, TextEditor, sql_spans};

/// Entries kept.
const KEPT: usize = 500;

/// A statement or command that was run.
pub struct ConsoleEntry {
    /// `YYYY-MM-DD HH:MM`, local time.
    when: String,
    text: String,
    /// A `\` command, not a statement.
    is_command: bool,
    /// What a command printed, shown under it.
    output: Vec<Line<'static>>,
}

/// What a key in the console asks of the page.
#[derive(Debug, PartialEq, Eq)]
pub enum ConsoleKey {
    Done,
    /// Run this command.
    Run(String),
    /// Esc, with no suggestions to close.
    Escape,
    ClearResults,
}

pub struct ConsolePanel {
    pub editor: TextEditor,
    entries: Vec<ConsoleEntry>,
    /// Where it was drawn, for mouse clicks and paging.
    pub area: Rect,
    left: usize,
    /// Lines scrolled up from the newest.
    scroll: usize,
}

impl ConsolePanel {
    pub fn new(history: InputHistory) -> Self {
        Self {
            editor: TextEditor::new(history),
            entries: Vec::new(),
            area: Rect::default(),
            left: 0,
            scroll: 0,
        }
    }

    /// Lists a statement or command that is about to run.
    pub fn record(&mut self, text: &str, is_command: bool) {
        self.entries.push(ConsoleEntry {
            when: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            text: text.to_string(),
            is_command,
            output: Vec::new(),
        });
        if self.entries.len() > KEPT {
            self.entries.remove(0);
        }
        self.scroll = 0;
    }

    /// Adds to what the newest command printed.
    pub fn print(&mut self, lines: Vec<Line<'static>>) {
        if let Some(last) = self.entries.last_mut() {
            last.output.extend(lines);
        }
    }

    /// Scrolls the history by `lines`, up when positive.
    pub fn scroll_by(&mut self, lines: isize) {
        self.scroll = self.scroll.saturating_add_signed(lines);
    }

    fn page(&self) -> usize {
        self.area.height.saturating_sub(3).max(1) as usize
    }

    /// The typed line as a command: its backslash added, and the words that
    /// are commands without one left bare.
    fn take_command(&mut self) -> Option<String> {
        let text = self.editor.buffer.text().trim().to_string();
        self.editor.menu = None;
        self.editor.buffer.clear();
        self.editor.history.reset();
        if text.is_empty() {
            return None;
        }
        Some(match text.as_str() {
            "\\help" | "\\quit" | "\\exit" => text[1..].to_string(),
            _ if text.starts_with(['\\', '.']) => text,
            _ => format!("\\{text}"),
        })
    }

    pub fn on_key(&mut self, key: KeyEvent, cache: &SchemaCache) -> ConsoleKey {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // One line, run with Enter; the editor's own chords stay there.
            KeyCode::Enter if alt => return self.run(),
            // With suggestions open Enter writes the highlighted one; it runs
            // the line when that is what is typed already.
            KeyCode::Enter => {
                if let Some(menu) = self.editor.menu.take() {
                    let typed = self.editor.fragment(&menu).to_string();
                    let exact = menu.selected_value() == Some(typed.as_str())
                        || self.editor.is_known_word(cache, &typed);
                    if !exact {
                        self.editor.accept(&menu);
                        return ConsoleKey::Done;
                    }
                }
                return self.run();
            }
            KeyCode::PageUp => {
                self.scroll += self.page();
                return ConsoleKey::Done;
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(self.page());
                return ConsoleKey::Done;
            }
            // Tab takes the suggestion too.
            KeyCode::Tab if self.editor.menu.is_some() => {
                if let Some(menu) = self.editor.menu.take() {
                    self.editor.accept(&menu);
                }
                return ConsoleKey::Done;
            }
            KeyCode::F(2 | 5) => return ConsoleKey::Done,
            KeyCode::Char('f' | 'o' | 'j') if ctrl => return ConsoleKey::Done,
            KeyCode::Up | KeyCode::Down if self.editor.menu.is_none() && !ctrl && !alt => {
                self.editor.recall(key.code == KeyCode::Up);
                return ConsoleKey::Done;
            }
            // Commands start with a backslash; no need to type it.
            KeyCode::Char(c)
                if !ctrl
                    && !alt
                    && c != '\\'
                    && c != '.'
                    && self.editor.buffer.text().is_empty() =>
            {
                self.editor.buffer.insert_char('\\');
            }
            _ => {}
        }
        match self.editor.on_key(key, cache, Scope::Commands) {
            Edit::Escape => ConsoleKey::Escape,
            Edit::ClearResults => ConsoleKey::ClearResults,
            _ => ConsoleKey::Done,
        }
    }

    fn run(&mut self) -> ConsoleKey {
        self.take_command()
            .map_or(ConsoleKey::Done, ConsoleKey::Run)
    }

    /// The entries newest next to the input line at the bottom.
    pub fn draw(&mut self, f: &mut Frame, area: Rect, focused: bool, server: Server) {
        self.area = area;
        let dim = Style::default().fg(Color::DarkGray);
        let outer = panel_block(" [3] Console ".into(), focused);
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
        for entry in &self.entries {
            let mut spans = Vec::new();
            if with_time {
                spans.push(Span::styled(entry.when.clone(), dim));
                spans.push(Span::styled(" │ ", dim));
            }
            let one_line = entry.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if entry.is_command {
                spans.push(Span::styled(one_line, Style::default().fg(Color::Cyan)));
            } else {
                spans.extend(sql_spans(&one_line, server));
            }
            all.push(Line::from(spans));
            all.extend(entry.output.iter().cloned());
        }
        let max_up = all.len().saturating_sub(history_h);
        self.scroll = self.scroll.min(max_up);
        let end = all.len() - self.scroll;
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
        let (_, col) = self.editor.buffer.position();
        let room = line.width as usize;
        if col < self.left {
            self.left = col;
        } else if room > 0 && col >= self.left + room {
            self.left = col + 1 - room;
        }
        f.render_widget(
            Paragraph::new(self.editor.buffer.text().to_string()).scroll((0, self.left as u16)),
            line,
        );
        if focused {
            f.set_cursor_position(Position::new(line.x + (col - self.left) as u16, line.y));
        }
    }

    /// Suggestions for the line being typed.
    pub fn draw_menu(&self, f: &mut Frame) {
        let Some(menu) = &self.editor.menu else {
            return;
        };
        let inner = Rect::new(
            self.area.x + 1,
            self.area.y + 1,
            self.area.width.saturating_sub(2),
            self.area.height.saturating_sub(2),
        );
        if inner.height == 0 {
            return;
        }
        menu.draw(
            f,
            &self.editor.buffer,
            inner.x + 2,
            inner.y + inner.height - 1,
            self.left,
        );
    }
}
