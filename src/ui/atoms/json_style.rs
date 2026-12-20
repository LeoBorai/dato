//! Colors for the tokens of a line of JSON.

use ratatui::style::{Color, Style};

/// The style of each character of a line of JSON.
pub fn json_styles(line: &[char]) -> Vec<Style> {
    let key = Style::default().fg(Color::LightBlue);
    let string = Style::default().fg(Color::Green);
    let number = Style::default().fg(Color::Yellow);
    let literal = Style::default().fg(Color::Magenta);
    let punct = Style::default().fg(Color::DarkGray);
    let n = line.len();
    let mut out = vec![Style::default(); n];
    let mut i = 0;
    while i < n {
        let c = line[i];
        let mut end = i + 1;
        if c == '"' {
            while end < n && line[end] != '"' {
                end += if line[end] == '\\' { 2 } else { 1 };
            }
            end = (end + 1).min(n);
            let next = line[end..].iter().find(|c| **c != ' ');
            let style = if next == Some(&':') { key } else { string };
            out[i..end].fill(style);
        } else if c.is_ascii_digit() || c == '-' {
            while end < n && (line[end].is_ascii_digit() || ".eE+-".contains(line[end])) {
                end += 1;
            }
            out[i..end].fill(number);
        } else if c.is_alphabetic() {
            while end < n && line[end].is_alphabetic() {
                end += 1;
            }
            let word: String = line[i..end].iter().collect();
            if matches!(word.as_str(), "true" | "false" | "null") {
                out[i..end].fill(literal);
            }
        } else if "{}[],:".contains(c) {
            out[i] = punct;
        }
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_colored_by_token() {
        let line: Vec<char> = "  \"a\": [1, true, \"x\"]".chars().collect();
        let s = json_styles(&line);
        let at = |c: usize| s[c].fg;
        assert_eq!(at(2), Some(Color::LightBlue));
        assert_eq!(at(7), Some(Color::DarkGray));
        assert_eq!(at(8), Some(Color::Yellow));
        assert_eq!(at(11), Some(Color::Magenta));
        assert_eq!(at(18), Some(Color::Green));
    }
}
