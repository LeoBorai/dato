//! Turns text with SGR color escapes (as the renderers write it) into
//! ratatui lines.

use nu_ansi_term::Style as NuStyle;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// The style after applying the SGR parameters `params` (`1;38;5;214`).
pub fn apply_sgr(mut style: Style, params: &str) -> Style {
    let mut codes = params.split(';').map(|p| {
        if p.is_empty() {
            0
        } else {
            p.parse::<u16>().unwrap_or(0)
        }
    });
    while let Some(code) = codes.next() {
        style = match code {
            0 => Style::default(),
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 => style.add_modifier(Modifier::UNDERLINED),
            7 => style.add_modifier(Modifier::REVERSED),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            27 => style.remove_modifier(Modifier::REVERSED),
            30..=37 => style.fg(Color::Indexed((code - 30) as u8)),
            39 => style.fg(Color::Reset),
            40..=47 => style.bg(Color::Indexed((code - 40) as u8)),
            49 => style.bg(Color::Reset),
            90..=97 => style.fg(Color::Indexed((code - 90 + 8) as u8)),
            100..=107 => style.bg(Color::Indexed((code - 100 + 8) as u8)),
            38 | 48 => {
                let color = match codes.next() {
                    Some(5) => codes.next().map(|n| Color::Indexed(n as u8)),
                    Some(2) => {
                        let mut c = || codes.next().unwrap_or(0) as u8;
                        Some(Color::Rgb(c(), c(), c()))
                    }
                    _ => None,
                };
                match (code, color) {
                    (38, Some(c)) => style.fg(c),
                    (_, Some(c)) => style.bg(c),
                    _ => style,
                }
            }
            _ => style,
        };
    }
    style
}

/// The ratatui style of a `nu_ansi_term` one.
pub fn from_nu(style: &NuStyle) -> Style {
    let prefix = style.prefix().to_string();
    let params = prefix
        .strip_prefix("\x1b[")
        .and_then(|p| p.strip_suffix('m'))
        .unwrap_or("");
    apply_sgr(Style::default(), params)
}

/// One line per `\n` of `text`, with its escapes applied as styles. Other
/// control characters are replaced so they never reach the terminal.
pub fn parse(text: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut style = Style::default();
    let mut run = String::new();
    let mut chars = text.chars().peekable();
    let flush = |run: &mut String, spans: &mut Vec<Span<'static>>, style: Style| {
        if !run.is_empty() {
            spans.push(Span::styled(std::mem::take(run), style));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\x1b' if chars.peek() == Some(&'[') => {
                chars.next();
                let mut params = String::new();
                let mut end = None;
                for p in chars.by_ref() {
                    if p.is_ascii_digit() || p == ';' {
                        params.push(p);
                    } else {
                        end = Some(p);
                        break;
                    }
                }
                if end == Some('m') {
                    flush(&mut run, &mut spans, style);
                    style = apply_sgr(style, &params);
                }
            }
            '\n' => {
                flush(&mut run, &mut spans, style);
                lines.push(Line::from(std::mem::take(&mut spans)));
            }
            '\r' => {}
            '\t' => run.push_str("    "),
            c if c.is_control() => run.push('\u{FFFD}'),
            c => run.push(c),
        }
    }
    flush(&mut run, &mut spans, style);
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_lines() {
        let lines = parse("\x1b[1;38;5;214mid\x1b[0m x\nnext");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[0].content, "id");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Indexed(214)));
        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(lines[0].spans[1].style, Style::default());
        assert_eq!(lines[1].spans[0].content, "next");
    }

    #[test]
    fn controls_never_pass_through() {
        let lines = parse("a\x1b[2Jb\x08c");
        let text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!text.contains('\x1b') && !text.contains('\x08'), "{text:?}");
    }

    #[test]
    fn nu_styles_convert() {
        let s = from_nu(&NuStyle::new().bold().fg(nu_ansi_term::Color::Green));
        assert_eq!(s.fg, Some(Color::Indexed(2)));
        assert!(s.add_modifier.contains(Modifier::BOLD));
    }
}
