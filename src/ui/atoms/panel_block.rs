//! The numbered panels of the shell, and the bordered block around one; the
//! border is brighter with the focus.

use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders};

/// The panels of the shell, numbered 1 to 3.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Panel {
    /// 1: SQL.
    Editor,
    /// 2: what statements returned.
    Results,
    /// 3: commands, and what they print.
    Console,
}

impl Panel {
    /// The panel a digit names.
    pub fn from_digit(c: char) -> Option<Self> {
        match c {
            '1' => Some(Self::Editor),
            '2' => Some(Self::Results),
            '3' => Some(Self::Console),
            _ => None,
        }
    }
}

pub fn panel_block(title: String, focused: bool) -> Block<'static> {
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
