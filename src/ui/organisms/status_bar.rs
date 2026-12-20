//! The line at the bottom: what the keys do in the panel that has the focus.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::cell_modal;
use crate::ui::atoms::Panel;

/// What decides the text.
pub struct StatusBar<'a> {
    /// Shown instead of the hints until the next key.
    pub notice: Option<&'a str>,
    pub cell_open: bool,
    pub running: bool,
    pub focus: Panel,
    pub wrapped: bool,
}

impl StatusBar<'_> {
    fn text(&self) -> String {
        if let Some(notice) = self.notice {
            notice.to_string()
        } else if self.cell_open {
            cell_modal::HINT.to_string()
        } else if self.running {
            "Running... Ctrl-C to cancel".to_string()
        } else if self.focus == Panel::Results {
            let wrap = if self.wrapped { "w unwrap" } else { "w wrap" };
            format!(
                "[2] Results · ↑/↓ row · ←/→ cell · Enter open cell · c copy row as JSON · C copy all · [ ] result · {wrap} · Ctrl+←/→ page · [1] editor · [3] console"
            )
        } else if self.focus == Panel::Console {
            "[3] Console · Enter run command · ↑/↓ history · Tab complete · PgUp/PgDn scroll · Ctrl-X clear · [1] editor · [2] results · Ctrl-C quit"
                .to_string()
        } else {
            "[1] Editor · Alt+Enter/F5 run · Ctrl+↑/↓ history · Ctrl-D delete line · Ctrl-X clear · Tab complete · F2 full screen · Ctrl-O $EDITOR · Alt+2 results · Alt+3 console · Ctrl-C quit".to_string()
        }
    }

    pub fn draw(&self, f: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        f.render_widget(Paragraph::new(Line::styled(self.text(), dim)), area);
    }
}
