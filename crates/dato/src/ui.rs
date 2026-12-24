//! Terminal UI components in atomic design, built on `crossterm`.
//!
//! - `atoms`: the smallest pieces: inputs, the text buffer, the clipboard, token styles.
//! - `molecules`: atoms that do one job together: a labeled field, the text editor,
//!   the suggestion list, finding text.
//! - `organisms`: complete pieces: the connect wizard, and the panels and dialogs
//!   of the full-screen shell.
//! - `templates`: where the organisms go on the screen.
//! - `pages`: a template filled with live organisms and wired to the session.
//!
//! Every component is a [`Widget`]: a state machine that takes key events and
//! renders lines. Components never touch the terminal themselves; [`term::run`]
//! drives a widget against a real terminal, and tests feed key events directly.

pub mod atoms;
pub mod form;
pub mod molecules;
pub mod organisms;
pub mod pages;
pub mod screen;
pub mod templates;
pub mod term;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use nu_ansi_term::{Color, Style};

use crate::server::Server;
use crate::store::Tag;

pub use form::{ConnectForm, Field, FieldValues};

/// The color that marks a server: the dot of its saved connections.
pub fn server_color(server: Server) -> Color {
    match server {
        Server::PostgreSql => Color::Cyan,
        Server::MySql => Color::Yellow,
        Server::Sqlite => Color::Purple,
        Server::File => Color::LightBlue,
        Server::MongoDb => Color::Green,
    }
}

/// The color of an environment tag.
pub fn tag_color(tag: Tag) -> Color {
    match tag {
        Tag::Local => Color::DarkGray,
        Tag::Testing => Color::Cyan,
        Tag::Development => Color::Blue,
        Tag::Staging => Color::Green,
        Tag::Production => Color::Red,
    }
}

/// Approximate sRGB of a terminal color, for contrast. Terminal palettes vary,
/// so this is the common xterm one.
fn rgb(color: Color) -> (u8, u8, u8) {
    match color {
        Color::Black => (0, 0, 0),
        Color::Red => (205, 0, 0),
        Color::Green => (0, 205, 0),
        Color::Yellow => (205, 205, 0),
        Color::Blue => (0, 0, 238),
        Color::Purple | Color::Magenta => (205, 0, 205),
        Color::Cyan => (0, 205, 205),
        Color::White => (229, 229, 229),
        Color::DarkGray => (85, 85, 85),
        Color::LightRed => (255, 0, 0),
        Color::LightGreen => (0, 255, 0),
        Color::LightYellow => (255, 255, 0),
        Color::LightBlue => (92, 92, 255),
        Color::LightPurple | Color::LightMagenta => (255, 0, 255),
        Color::LightCyan => (0, 255, 255),
        Color::LightGray => (229, 229, 229),
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (128, 128, 128),
    }
}

/// WCAG relative luminance, 0 (black) to 1 (white).
fn luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let lin = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// Black or white, whichever reads better on a background of `bg`.
pub fn text_on(bg: Color) -> Color {
    let l = luminance(rgb(bg));
    // Contrast ratios against white and black.
    let white = 1.05 / (l + 0.05);
    let black = (l + 0.05) / 0.05;
    if black > white {
        Color::Black
    } else {
        Color::White
    }
}

/// How a server is named to the user.
pub fn server_title(server: Server) -> &'static str {
    match server {
        Server::PostgreSql => "PostgreSQL",
        Server::MySql => "MySQL",
        Server::Sqlite => "SQLite",
        Server::File => "Files",
        Server::MongoDb => "MongoDB",
    }
}

/// What a widget wants after handling a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step<T> {
    /// Keep reading keys.
    Continue,
    /// Finished with a value.
    Done(T),
    /// The user gave up (Esc or Ctrl-C).
    Cancel,
}

/// One rendered line: styled spans, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line(pub Vec<(Style, String)>);

impl Line {
    pub fn plain(text: impl Into<String>) -> Self {
        Line(vec![(Style::new(), text.into())])
    }

    pub fn styled(style: Style, text: impl Into<String>) -> Self {
        Line(vec![(style, text.into())])
    }

    pub fn push(&mut self, style: Style, text: impl Into<String>) {
        self.0.push((style, text.into()));
    }

    pub fn extend(&mut self, other: Line) {
        self.0.extend(other.0);
    }

    /// The text without styling.
    pub fn text(&self) -> String {
        self.0.iter().map(|(_, t)| t.as_str()).collect()
    }

    /// The text with ANSI styling.
    pub fn ansi(&self) -> String {
        self.0
            .iter()
            .map(|(s, t)| s.paint(t.as_str()).to_string())
            .collect()
    }
}

/// An interactive component.
pub trait Widget {
    type Output;

    fn on_key(&mut self, key: KeyEvent) -> Step<Self::Output>;

    fn render(&self) -> Vec<Line>;

    /// Whether the widget takes over the whole screen, which it gets back on
    /// exit, instead of drawing a block below the cursor.
    fn fullscreen(&self) -> bool {
        false
    }

    /// The terminal is now `columns` x `rows`. Called before the redraw.
    fn on_resize(&mut self, _columns: u16, _rows: u16) {}
}

/// Esc, or Ctrl-C (which arrives as a key while the terminal is in raw mode).
pub fn is_cancel(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

/// Whether the event is a press (or repeat), as opposed to a release.
pub fn is_press(key: &KeyEvent) -> bool {
    key.kind != KeyEventKind::Release
}

#[cfg(test)]
pub(crate) mod test_keys {
    //! Key-event helpers for component tests.

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    pub fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    pub fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// One `Char` event per character of `s`.
    pub fn typed(s: &str) -> Vec<KeyEvent> {
        s.chars().map(|c| key(KeyCode::Char(c))).collect()
    }

    pub fn enter() -> KeyEvent {
        key(KeyCode::Enter)
    }

    /// Feeds `keys` to `w`, returning the first non-`Continue` step.
    pub fn feed<W: super::Widget>(
        w: &mut W,
        keys: impl IntoIterator<Item = KeyEvent>,
    ) -> super::Step<W::Output> {
        for k in keys {
            match w.on_key(k) {
                super::Step::Continue => {}
                other => return other,
            }
        }
        super::Step::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_text_is_black_or_white_by_contrast() {
        assert_eq!(text_on(tag_color(Tag::Local)), Color::White);
        assert_eq!(text_on(tag_color(Tag::Testing)), Color::Black);
        assert_eq!(text_on(tag_color(Tag::Development)), Color::White);
        assert_eq!(text_on(tag_color(Tag::Staging)), Color::Black);
        assert_eq!(text_on(tag_color(Tag::Production)), Color::White);
        assert_eq!(text_on(Color::Yellow), Color::Black);
        assert_eq!(text_on(Color::Rgb(10, 10, 10)), Color::White);
    }
}
