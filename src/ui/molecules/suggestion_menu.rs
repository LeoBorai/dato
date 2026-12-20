//! The list of suggestions that opens next to the cursor.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear as ClearWidget, List, ListItem, ListState};
use unicode_width::UnicodeWidthStr;

use crate::editor::Candidate;
use crate::ui::atoms::TextBuffer;

/// Most suggestions shown at once.
const MENU_ROWS: usize = 10;

/// Suggestions for the fragment before the cursor.
pub struct SuggestionMenu {
    pub items: Vec<Candidate>,
    pub selected: usize,
    /// Byte offset in the buffer where the completed fragment starts.
    pub start: usize,
}

impl SuggestionMenu {
    pub fn select_next(&mut self) {
        self.selected = (self.selected + 1) % self.items.len();
    }

    pub fn select_previous(&mut self) {
        self.selected = (self.selected + self.items.len() - 1) % self.items.len();
    }

    pub fn selected_value(&self) -> Option<&str> {
        self.items.get(self.selected).map(|c| c.value.as_str())
    }

    /// The suggestions under the cursor line at `cursor_y`; `text_x` is the
    /// screen column of the text's first column, `left` how far it is scrolled.
    pub fn draw(&self, f: &mut Frame, input: &TextBuffer, text_x: u16, cursor_y: u16, left: usize) {
        let menu = self;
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
                spans.push(Span::styled(c.kind.label(), dim));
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
}
