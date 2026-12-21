//! The menu that asks in which format to copy every row of a result.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Csv,
    Json,
    Sql,
}

impl CopyFormat {
    const ALL: [Self; 3] = [Self::Csv, Self::Json, Self::Sql];

    pub fn name(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::Sql => "SQL INSERTs",
        }
    }
}

/// What a key did to the menu.
#[derive(Debug, PartialEq, Eq)]
pub enum CopyKey {
    Keep,
    Cancel,
    Pick(CopyFormat),
}

#[derive(Default)]
pub struct CopyMenu {
    selected: usize,
}

impl CopyMenu {
    pub fn hint(&self) -> &'static str {
        "Copy all rows · ↑/↓ choose · Enter copy · c CSV · j JSON · s SQL · Esc cancel"
    }

    pub fn on_key(&mut self, key: KeyEvent) -> CopyKey {
        let n = CopyFormat::ALL.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return CopyKey::Cancel,
            KeyCode::Up | KeyCode::BackTab => self.selected = (self.selected + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => self.selected = (self.selected + 1) % n,
            KeyCode::Enter => return CopyKey::Pick(CopyFormat::ALL[self.selected]),
            KeyCode::Char('c' | 'C') => return CopyKey::Pick(CopyFormat::Csv),
            KeyCode::Char('j' | 'J') => return CopyKey::Pick(CopyFormat::Json),
            KeyCode::Char('s' | 'S') => return CopyKey::Pick(CopyFormat::Sql),
            _ => {}
        }
        CopyKey::Keep
    }

    pub fn draw(&self, f: &mut Frame) {
        let screen = f.area();
        let width = 30.min(screen.width);
        let height = (CopyFormat::ALL.len() as u16 + 2).min(screen.height);
        let rect = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(" Copy all rows as ");
        let inner = block.inner(rect);
        f.render_widget(Clear, rect);
        f.render_widget(block, rect);
        let lines: Vec<Line> = CopyFormat::ALL
            .iter()
            .enumerate()
            .map(|(i, fmt)| {
                if i == self.selected {
                    Line::styled(
                        format!("> {}", fmt.name()),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Line::raw(format!("  {}", fmt.name()))
                }
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn arrows_and_enter_pick() {
        let mut m = CopyMenu::default();
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            CopyKey::Pick(CopyFormat::Csv)
        );
        m.on_key(key(KeyCode::Down));
        m.on_key(key(KeyCode::Down));
        assert_eq!(
            m.on_key(key(KeyCode::Enter)),
            CopyKey::Pick(CopyFormat::Sql)
        );
    }

    #[test]
    fn letters_pick_and_esc_cancels() {
        let mut m = CopyMenu::default();
        assert_eq!(
            m.on_key(key(KeyCode::Char('j'))),
            CopyKey::Pick(CopyFormat::Json)
        );
        assert_eq!(m.on_key(key(KeyCode::Esc)), CopyKey::Cancel);
    }
}
