//! Finding text in a longer text: the query being typed, where it matches, and
//! the lines of the text cut to a width.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// The text cut into lines of at most `width` characters: the line it comes
/// from, and the characters it takes.
pub fn wrap_lines(text: &str, width: usize) -> Vec<(usize, usize, usize)> {
    let width = width.max(1);
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let n = line.chars().count();
        let mut from = 0;
        loop {
            let to = (from + width).min(n);
            out.push((i, from, to));
            if to >= n {
                break;
            }
            from = to;
        }
    }
    out
}

#[derive(Default)]
pub struct FindText {
    /// Text typed to find, and whether it is being typed.
    pub query: String,
    pub typing: bool,
    /// Where it matches: line, first and last character.
    pub matches: Vec<(usize, usize, usize)>,
    pub current: usize,
    /// Scroll to the current match on the next draw.
    pub reveal: bool,
}

impl FindText {
    /// Looks for the query again in `text`, ignoring case, and goes to the
    /// first match.
    pub fn find(&mut self, text: &str) {
        self.matches.clear();
        self.current = 0;
        if self.query.is_empty() {
            return;
        }
        let lower = |s: &str| -> Vec<char> {
            s.chars()
                .map(|c| c.to_lowercase().next().unwrap_or(c))
                .collect()
        };
        let needle = lower(&self.query);
        let mut found = Vec::new();
        for (i, line) in text.split('\n').enumerate() {
            let hay = lower(line);
            let mut at = 0;
            while at + needle.len() <= hay.len() {
                if hay[at..at + needle.len()] == needle[..] {
                    found.push((i, at, at + needle.len()));
                    at += needle.len();
                } else {
                    at += 1;
                }
            }
        }
        self.matches = found;
        self.reveal = true;
    }

    pub fn step(&mut self, forward: bool) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        self.current = if forward {
            (self.current + 1) % n
        } else {
            (self.current + n - 1) % n
        };
        self.reveal = true;
    }

    /// Clears the query and its matches.
    pub fn clear(&mut self, text: &str) {
        self.query.clear();
        self.find(text);
    }

    /// A key while the query is being typed.
    pub fn on_typing_key(&mut self, key: KeyEvent, text: &str) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.clear(text);
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                self.query.pop();
                self.find(text);
            }
            KeyCode::Char(c) if !ctrl => {
                self.query.push(c);
                self.find(text);
            }
            _ => {}
        }
    }

    /// The line under the text: the query with its count, or a hint.
    pub fn bar(&self) -> Line<'static> {
        let dim = Style::default().fg(Color::DarkGray);
        if self.typing || !self.query.is_empty() {
            let count = if self.matches.is_empty() {
                "no match".to_string()
            } else {
                format!("{}/{}", self.current + 1, self.matches.len())
            };
            let cursor = if self.typing { "▏" } else { "" };
            Line::from(vec![
                Span::styled("/", Style::default().fg(Color::Cyan)),
                Span::raw(format!("{}{cursor}", self.query)),
                Span::styled(format!("  {count}"), dim),
            ])
        } else {
            Line::styled("/ find · n/N next/previous · c copy · Esc close", dim)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_ignores_case_and_steps_around() {
        let text = "Alpha beta\nalpha";
        let mut f = FindText {
            query: "ALPHA".into(),
            ..Default::default()
        };
        f.find(text);
        assert_eq!(f.matches, vec![(0, 0, 5), (1, 0, 5)]);
        f.step(true);
        assert_eq!(f.current, 1);
        f.step(true);
        assert_eq!(f.current, 0);
    }

    #[test]
    fn long_lines_wrap() {
        assert_eq!(
            wrap_lines("Alpha beta\nalpha", 4),
            vec![(0, 0, 4), (0, 4, 8), (0, 8, 10), (1, 0, 4), (1, 4, 5)]
        );
    }
}
