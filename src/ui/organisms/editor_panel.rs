//! Panel 1: the SQL editor, with line numbers and highlighting.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::server::Server;
use crate::ui::atoms::{InputHistory, panel_block};
use crate::ui::molecules::{TextEditor, sql_highlight};

pub struct EditorPanel {
    pub editor: TextEditor,
    /// Where it was drawn, for mouse clicks.
    pub area: Rect,
    /// First visible column and line.
    left: usize,
    top: usize,
    /// Width of the line numbers beside the query, with their space.
    gutter_w: u16,
}

impl EditorPanel {
    pub fn new(history: InputHistory) -> Self {
        Self {
            editor: TextEditor::new(history),
            area: Rect::default(),
            left: 0,
            top: 0,
            gutter_w: 3,
        }
    }

    pub fn draw(
        &mut self,
        f: &mut Frame,
        area: Rect,
        focused: bool,
        fullscreen: bool,
        server: Server,
    ) {
        self.area = area;
        let dim = Style::default().fg(Color::DarkGray);
        let title = if fullscreen {
            " [1] Editor · full screen (F2 to close) "
        } else {
            " [1] Editor "
        };
        let outer = panel_block(title.to_string(), focused);
        let inner = outer.inner(area);
        f.render_widget(outer, area);
        let buffer = &self.editor.buffer;
        let digits = buffer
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

        let (row, col) = buffer.position();
        let height = inner.height as usize;
        if row < self.top {
            self.top = row;
        } else if row >= self.top + height {
            self.top = row + 1 - height;
        }
        let width = text.width as usize;
        if col < self.left {
            self.left = col;
        } else if col >= self.left + width {
            self.left = col + 1 - width;
        }

        let lines: Vec<Line> = sql_highlight(buffer.text(), server)
            .into_iter()
            .skip(self.top)
            .take(height)
            .collect();
        let numbers: usize = (self.gutter_w - 1) as usize;
        let marks: Vec<Line> = (0..lines.len())
            .map(|i| Line::styled(format!("{:>numbers$} ", self.top + i + 1), dim))
            .collect();
        f.render_widget(Paragraph::new(marks), gutter);
        f.render_widget(Paragraph::new(lines).scroll((0, self.left as u16)), text);

        if focused {
            f.set_cursor_position(Position::new(
                text.x + (col - self.left) as u16,
                text.y + (row - self.top) as u16,
            ));
        }
    }

    /// Suggestions for the text at the cursor: under its line when there is
    /// room, above it otherwise.
    pub fn draw_menu(&self, f: &mut Frame) {
        let Some(menu) = &self.editor.menu else {
            return;
        };
        let (row, _) = self.editor.buffer.position();
        menu.draw(
            f,
            &self.editor.buffer,
            self.area.x + 1 + self.gutter_w,
            self.area.y + 1 + (row - self.top) as u16,
            self.left,
        );
    }
}
