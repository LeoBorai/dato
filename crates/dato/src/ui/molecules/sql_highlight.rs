//! SQL with its whitespace made visible, as ratatui lines.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::editor::spans_with;
use crate::server::Server;
use crate::ui::atoms::ansi;

/// `text` as colored spans, on one line, with its whitespace as typed.
pub fn sql_spans(text: &str, server: Server) -> Vec<Span<'static>> {
    spans_with(text, server)
        .into_iter()
        .map(|(style, token)| Span::styled(token, ansi::from_nu(&style)))
        .collect()
}

/// `text` with SQL highlighting, one line per line break. Spaces show as `·`
/// and each line break as `↵`, both dimmed.
pub fn sql_highlight(text: &str, server: Server) -> Vec<Line<'static>> {
    let faint = Style::default().fg(Color::DarkGray);
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    for (style, token) in spans_with(text, server) {
        let style = ansi::from_nu(&style);
        for (i, part) in token.split('\n').enumerate() {
            if i > 0 {
                lines
                    .last_mut()
                    .expect("one line at least")
                    .push(Span::styled("↵", faint));
                lines.push(Vec::new());
            }
            let line = lines.last_mut().expect("one line at least");
            let mut run = String::new();
            let mut spaces = String::new();
            for c in part.chars() {
                if c == ' ' {
                    if !run.is_empty() {
                        line.push(Span::styled(std::mem::take(&mut run), style));
                    }
                    spaces.push('·');
                } else {
                    if !spaces.is_empty() {
                        line.push(Span::styled(std::mem::take(&mut spaces), faint));
                    }
                    run.push(c);
                }
            }
            if !run.is_empty() {
                line.push(Span::styled(run, style));
            }
            if !spaces.is_empty() {
                line.push(Span::styled(spaces, faint));
            }
        }
    }
    lines.into_iter().map(Line::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_is_visible() {
        let lines = sql_highlight("select  1\nfrom t", Server::Sqlite);
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(text(&lines[0]), "select··1↵");
        assert_eq!(text(&lines[1]), "from·t");
    }
}
