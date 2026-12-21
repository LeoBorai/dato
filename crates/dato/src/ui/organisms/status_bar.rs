//! The line at the bottom: what the keys do in the panel that has the focus.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::ui::atoms::Panel;

/// Where to contribute.
pub const REPO_URL: &str = "https://github.com/LeoBorai/dato";
const LINK_TEXT: &str = "Contribute";

/// What decides the text.
pub struct StatusBar<'a> {
    /// Shown instead of the hints until the next key.
    pub notice: Option<&'a str>,
    /// The hint of the cell modal, when one is open.
    pub cell_hint: Option<String>,
    pub running: bool,
    pub focus: Panel,
    pub wrapped: bool,
}

/// The keys of the history: Option on a Mac, where Ctrl+arrows are taken by the system.
fn history_keys() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌥+↑/↓ history"
    } else {
        "Ctrl+↑/↓ history"
    }
}

/// The keys that turn result pages: the same modifier as the history.
fn page_keys() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌥+←/→ page"
    } else {
        "Ctrl+←/→ page"
    }
}

impl StatusBar<'_> {
    fn text(&self) -> String {
        if let Some(notice) = self.notice {
            notice.to_string()
        } else if let Some(hint) = &self.cell_hint {
            hint.clone()
        } else if self.running {
            "Running... Ctrl-C to cancel".to_string()
        } else if self.focus == Panel::Results {
            let wrap = if self.wrapped { "w unwrap" } else { "w wrap" };
            format!(
                "[2] Results · ↑/↓ row · ←/→ cell · Enter open cell · f/F filter · y copy cell · Y copy row as JSON · Ctrl+y copy all · [ ] result · {wrap} · {} · [1] editor · [3] console",
                page_keys()
            )
        } else if self.focus == Panel::Console {
            "[3] Console · Enter run command · ↑/↓ history · Tab complete · PgUp/PgDn scroll · Ctrl-X clear · [1] editor · [2] results · Ctrl-C quit"
                .to_string()
        } else {
            format!(
                "[1] Editor · Alt+Enter/F5 run · {} · Ctrl-D delete line · Ctrl-X clear · Tab complete · F2 full screen · Ctrl-O $EDITOR · Ctrl+2 results · Ctrl+3 console · Ctrl-C quit",
                history_keys()
            )
        }
    }

    /// Draws the hints, and at the right end the link to contribute with the
    /// version. Returns where the link is, for clicks.
    pub fn draw(&self, f: &mut Frame, area: Rect) -> Rect {
        let dim = Style::default().fg(Color::DarkGray);
        let version = format!("v{}", env!("CARGO_PKG_VERSION"));
        let right = (LINK_TEXT.len() + 2 + version.len()) as u16;
        if area.width <= right + 8 {
            f.render_widget(Paragraph::new(Line::styled(self.text(), dim)), area);
            return Rect::default();
        }
        let left = Rect::new(area.x, area.y, area.width - right - 1, 1);
        f.render_widget(Paragraph::new(Line::styled(self.text(), dim)), left);
        let at = Rect::new(area.right() - right, area.y, right, 1);
        let link = Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::UNDERLINED);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(LINK_TEXT, link),
                Span::raw("  "),
                Span::styled(version, Style::default().fg(Color::Yellow)),
            ])),
            at,
        );
        Rect::new(at.x, at.y, LINK_TEXT.len() as u16, 1)
    }
}
