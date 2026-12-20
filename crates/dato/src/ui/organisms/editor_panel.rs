//! Panel 1: the SQL editor, with line numbers and highlighting.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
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
    /// Where the text was drawn, for mapping the mouse to a position in it.
    text_area: Rect,
}

/// `line` with the characters from `from` to `to` (character offsets) shown
/// reversed. `to` is `None` for "to the end of the line".
fn select_chars(line: Line<'static>, from: usize, to: Option<usize>) -> Line<'static> {
    let mut at = 0;
    let mut spans: Vec<Span<'static>> = Vec::new();
    for span in line.spans {
        let n = span.content.chars().count();
        let (a, b) = (at, at + n);
        at = b;
        let lo = from.clamp(a, b) - a;
        let hi = to.map_or(b, |t| t.clamp(a, b)) - a;
        if lo >= hi {
            spans.push(span);
            continue;
        }
        let chars: Vec<char> = span.content.chars().collect();
        let part = |r: std::ops::Range<usize>| chars[r].iter().collect::<String>();
        if lo > 0 {
            spans.push(Span::styled(part(0..lo), span.style));
        }
        spans.push(Span::styled(
            part(lo..hi),
            span.style.add_modifier(Modifier::REVERSED),
        ));
        if hi < n {
            spans.push(Span::styled(part(hi..n), span.style));
        }
    }
    Line::from(spans)
}

impl EditorPanel {
    pub fn new(history: InputHistory) -> Self {
        Self {
            editor: TextEditor::new(history),
            area: Rect::default(),
            left: 0,
            top: 0,
            gutter_w: 3,
            text_area: Rect::default(),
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

        self.text_area = text;
        let selection = buffer.selection();
        // Byte offset where each line starts, to find what is selected in it.
        let mut starts = vec![0usize];
        starts.extend(buffer.text().match_indices('\n').map(|(i, _)| i + 1));
        let lines: Vec<Line> = sql_highlight(buffer.text(), server)
            .into_iter()
            .enumerate()
            .skip(self.top)
            .take(height)
            .map(|(i, line)| {
                let Some((from, to)) = selection else {
                    return line;
                };
                let start = starts[i];
                let end = starts.get(i + 1).map_or(buffer.text().len() + 1, |n| n - 1);
                // Not touching this line.
                if to <= start || from > end {
                    return line;
                }
                let chars =
                    |upto: usize| buffer.text()[start..upto.clamp(start, end)].chars().count();
                let a = chars(from);
                let b = (to <= end).then(|| chars(to));
                select_chars(line, a, b)
            })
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

    /// The byte offset of the text under a screen position, `None` outside
    /// the text.
    pub fn offset_at(&self, at: Position) -> Option<usize> {
        let t = self.text_area;
        if !t.contains(at) {
            return None;
        }
        let row = self.top + (at.y - t.y) as usize;
        let col = self.left + (at.x - t.x) as usize;
        Some(self.editor.buffer.offset_at(row, col))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> Vec<(String, bool)> {
        line.spans
            .iter()
            .map(|s| {
                (
                    s.content.to_string(),
                    s.style.add_modifier.contains(Modifier::REVERSED),
                )
            })
            .collect()
    }

    #[test]
    fn selected_characters_are_reversed_across_spans() {
        let line = Line::from(vec![Span::raw("select"), Span::raw(" "), Span::raw("name")]);
        assert_eq!(
            text(&select_chars(line.clone(), 2, Some(8))),
            [
                ("se".into(), false),
                ("lect".into(), true),
                (" ".into(), true),
                ("n".into(), true),
                ("ame".into(), false),
            ]
        );
        // To the end of the line.
        let tail = text(&select_chars(line, 7, None));
        assert_eq!(
            tail,
            [
                ("select".into(), false),
                (" ".into(), false),
                ("name".into(), true)
            ]
        );
    }
}
