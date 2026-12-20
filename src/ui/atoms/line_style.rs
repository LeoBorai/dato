//! Styling and trimming of rendered lines, by screen column.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// The stretch of screen columns of each column of a table, read off the rule
/// under its header, where `╪` marks the lines between columns.
pub fn column_ranges(rule: &Line<'static>) -> Vec<(usize, usize)> {
    let text: String = rule.spans.iter().map(|s| s.content.as_ref()).collect();
    let mut out = Vec::new();
    let mut from = 0;
    let mut at = 0;
    for ch in text.chars() {
        if ch == '╪' {
            out.push((from, at));
            from = at + 1;
        }
        at += UnicodeWidthChar::width(ch).unwrap_or(0);
    }
    out.push((from, at));
    out
}

/// Gives the characters of `line` between screen columns `from` and `to` the
/// `style`, on top of what they have.
pub fn patch_range(line: &mut Line<'static>, from: usize, to: usize, style: Style) {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut col = 0;
    for span in std::mem::take(&mut line.spans) {
        let mut text = String::new();
        let mut inside = false;
        let flush = |text: &mut String, inside: bool, out: &mut Vec<Span<'static>>| {
            if !text.is_empty() {
                let base = span.style;
                let style = if inside { base.patch(style) } else { base };
                out.push(Span::styled(std::mem::take(text), style));
            }
        };
        for ch in span.content.chars() {
            let now = col >= from && col < to;
            if now != inside {
                flush(&mut text, inside, &mut out);
            }
            inside = now;
            text.push(ch);
            col += UnicodeWidthChar::width(ch).unwrap_or(0);
        }
        flush(&mut text, inside, &mut out);
    }
    line.spans = out;
}

/// Drops the first and last character of a table line: the outer border.
pub fn trim_edges(line: &mut Line<'static>) {
    if let Some(first) = line.spans.first_mut() {
        let mut chars = first.content.chars();
        chars.next();
        first.content = chars.as_str().to_string().into();
    }
    if let Some(last) = line.spans.last_mut() {
        let mut text = last.content.to_string();
        text.pop();
        last.content = text.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn columns_are_read_off_the_rule() {
        let rule = Line::from("═══╪═════╪══");
        assert_eq!(column_ranges(&rule), vec![(0, 3), (4, 9), (10, 12)]);
        let mut line = Line::from("ab│cd");
        patch_range(&mut line, 3, 5, Style::default().fg(Color::Red));
        assert_eq!(line.spans.len(), 2);
        assert_eq!(line.spans[1].content, "cd");
    }
}
