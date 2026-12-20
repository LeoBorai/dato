//! The welcome screen: the logo and a modal with the saved connections.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nu_ansi_term::{Color, Style};
use unicode_width::UnicodeWidthStr;

use crate::server::Server;
use crate::store::Tag;
use crate::ui::{Line, Step, Widget, is_cancel, server_color, server_title, tag_color};

const LOGO: &str = "\
██████╗  █████╗ ████████╗ ██████╗
██╔══██╗██╔══██╗╚══██╔══╝██╔═══██╗
██║  ██║███████║   ██║   ██║   ██║
██║  ██║██╔══██║   ██║   ██║   ██║
██████╔╝██║  ██║   ██║   ╚██████╔╝
╚═════╝ ╚═╝  ╚═╝   ╚═╝    ╚═════╝";

/// Gradient stops, left to right: PostgreSQL, MySQL and SQLite.
const GRADIENT: [(u8, u8, u8); 3] = [(0, 200, 230), (255, 200, 0), (170, 90, 230)];

/// The gradient color at `t` in `0.0..=1.0`.
fn gradient_at(t: f32) -> Color {
    let scaled = t.clamp(0.0, 1.0) * (GRADIENT.len() - 1) as f32;
    let i = (scaled as usize).min(GRADIENT.len() - 2);
    let f = scaled - i as f32;
    let (a, b) = (GRADIENT[i], GRADIENT[i + 1]);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
    Color::Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// One line with the gradient spread over `width` columns, .
fn gradient_line(text: &str, width: usize) -> Line {
    let mut line = Line::default();
    for (col, c) in text.chars().enumerate() {
        let t = col as f32 / width.saturating_sub(1).max(1) as f32;
        line.push(Style::new().bold().fg(gradient_at(t)), c.to_string());
    }
    line
}

/// A saved connection as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WelcomeItem {
    pub name: String,
    /// The database's name, or the file for SQLite.
    pub database: String,
    /// `host:port` and the user; `None` for a file.
    pub endpoint: Option<(String, String)>,
    pub server: Server,
    pub tag: Option<Tag>,
    /// The data format of a file connection, shown instead of its name.
    pub format: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeChoice {
    /// Ctrl+C: leave the app.
    Quit,
    /// Run the connect wizard.
    New,
    /// Index into the items given to [`Welcome::new`].
    Saved(usize),
    /// Edit the saved connection at this index.
    Edit(usize),
}

pub struct Welcome {
    items: Vec<WelcomeItem>,
    /// 0 is "Connect to database/Open a file"; `n` is saved connection `n - 1`.
    selected: usize,
    /// Terminal `(columns, rows)`; when set, the screen is centered in it.
    size: Option<(usize, usize)>,
}

/// Indents every line of `block` so the block is centered in `columns`.
fn center_block(block: &mut [Line], columns: usize) {
    let width = block.iter().map(|l| l.text().width()).max().unwrap_or(0);
    let pad = columns.saturating_sub(width) / 2;
    for line in block {
        line.0.insert(0, (Style::new(), " ".repeat(pad)));
    }
}

impl Welcome {
    pub fn new(items: Vec<WelcomeItem>) -> Self {
        Self {
            items,
            selected: 0,
            size: None,
        }
    }

    /// Centers the screen in a terminal of `columns` x `rows`.
    pub fn centered(mut self, columns: usize, rows: usize) -> Self {
        self.size = Some((columns, rows));
        self
    }

    fn rows(&self) -> usize {
        self.items.len() + 1
    }

    fn choice(&self) -> WelcomeChoice {
        match self.selected {
            0 => WelcomeChoice::New,
            n => WelcomeChoice::Saved(n - 1),
        }
    }
}

impl Widget for Welcome {
    type Output = WelcomeChoice;

    fn on_key(&mut self, key: KeyEvent) -> Step<WelcomeChoice> {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Step::Done(WelcomeChoice::Quit);
        }
        if is_cancel(&key) {
            return Step::Cancel;
        }
        let n = self.rows();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.selected = (self.selected + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => self.selected = (self.selected + 1) % n,
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = n - 1,
            KeyCode::Enter => return Step::Done(self.choice()),
            KeyCode::Char('e') if self.selected > 0 => {
                return Step::Done(WelcomeChoice::Edit(self.selected - 1));
            }
            _ => {}
        }
        Step::Continue
    }

    fn render(&self) -> Vec<Line> {
        let (mut logo, mut modal, mut hint) = self.sections();
        let Some((columns, rows)) = self.size else {
            logo.push(Line::default());
            logo.extend(modal);
            logo.extend(hint);
            return logo;
        };
        center_block(&mut logo, columns);
        center_block(&mut modal, columns);
        center_block(&mut hint, columns);
        let height = logo.len() + 1 + modal.len() + hint.len();
        let mut out = vec![Line::default(); rows.saturating_sub(height) / 2];
        out.extend(logo);
        out.push(Line::default());
        out.extend(modal);
        out.extend(hint);
        out
    }
}

impl Welcome {
    /// The logo, the modal box and the hint line.
    fn sections(&self) -> (Vec<Line>, Vec<Line>, Vec<Line>) {
        let accent = Style::new().bold().fg(Color::Cyan);
        let border = Style::new().fg(Color::DarkGray);
        let logo_width = LOGO.lines().map(|l| l.width()).max().unwrap_or(0);
        let logo: Vec<Line> = LOGO.lines().map(|l| gradient_line(l, logo_width)).collect();
        let mut out: Vec<Line> = Vec::new();

        // Modal body: each row is its spans, without the border.
        let mut rows: Vec<Line> = Vec::new();
        let marker = |i: usize| if i == self.selected { "> " } else { "  " };
        let text = |i: usize| {
            if i == self.selected {
                accent
            } else {
                Style::new()
            }
        };
        rows.push(Line::styled(
            text(0),
            format!("{}+ Connect to database/Open a file", marker(0)),
        ));
        let mut width = rows[0].text().width();
        let saved: Vec<Line> = self
            .items
            .iter()
            .enumerate()
            .flat_map(|(i, item)| {
                let i = i + 1;
                // The database, its environment and its kind, then where and as whom.
                let dim = Style::new().fg(Color::DarkGray);
                let mut first = Line::styled(text(i), marker(i));
                first.push(Style::new().fg(server_color(item.server)), "●");
                first.push(text(i), format!(" {}", item.database));
                if let Some(format) = item.format.as_ref().filter(|f| !f.is_empty()) {
                    first.push(dim, format!(" ({format})"));
                } else if item.format.is_none() && item.name != item.database {
                    first.push(dim, format!(" ({})", item.name));
                }
                if let Some(tag) = item.tag {
                    let style = Style::new().fg(tag_color(tag));
                    first.push(style, format!(" [{}]", tag.name()));
                }
                // In the server's color, not bold, even on the selected row.
                let kind = Style::new().fg(server_color(item.server));
                first.push(kind, format!(" {}", server_title(item.server)));
                let second = match &item.endpoint {
                    Some((at, user)) => format!("    {at} · {user}"),
                    None => "    local file".to_string(),
                };
                vec![first, Line::styled(dim, second)]
            })
            .collect();
        width = saved
            .iter()
            .map(|l| l.text().width())
            .fold(width, usize::max);
        if !saved.is_empty() {
            rows.push(Line::styled(border, "─".repeat(width)));
            rows.extend(saved);
        }

        out.push(Line::styled(border, format!("┌─{}─┐", "─".repeat(width))));
        for row in rows {
            let pad = width - row.text().width();
            let mut line = Line::styled(border, "│ ");
            line.extend(row);
            line.push(Style::new(), " ".repeat(pad));
            line.push(border, " │");
            out.push(line);
        }
        out.push(Line::styled(border, format!("└─{}─┘", "─".repeat(width))));
        let hint = vec![Line::styled(
            border,
            "Up/Down to choose, Enter to select, e to edit, Esc for an empty shell, Ctrl+C to quit",
        )];
        (logo, out, hint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_keys::{ctrl, enter, feed, key};

    fn item(name: &str, server: Server) -> WelcomeItem {
        WelcomeItem {
            name: name.into(),
            database: "shop".into(),
            endpoint: Some(("localhost:5432".into(), "username".into())),
            server,
            tag: None,
            format: None,
        }
    }

    #[test]
    fn database_then_environment_then_type_and_the_type_is_not_bold() {
        let w = Welcome::new(vec![WelcomeItem {
            tag: Some(Tag::Production),
            ..item("a", Server::Sqlite)
        }]);
        let s = screen(&w);
        assert!(s.contains("● shop (a) [production] SQLite"), "{s}");
        let (_, _, _) = w.sections();
        let rows = w.render();
        let line = rows.iter().find(|l| l.text().contains("SQLite")).unwrap();
        let (style, _) = line.0.iter().find(|(_, t)| t.contains("SQLite")).unwrap();
        assert!(!style.is_bold);
        assert_eq!(style.foreground, Some(server_color(Server::Sqlite)));
    }

    #[test]
    fn files_show_their_format_instead_of_the_name() {
        let w = Welcome::new(vec![WelcomeItem {
            database: "orders.csv".into(),
            endpoint: None,
            format: Some("CSV, JSON".into()),
            ..item("mine", Server::File)
        }]);
        let s = screen(&w);
        assert!(s.contains("orders.csv (CSV, JSON)"), "{s}");
        assert!(!s.contains("(mine)"), "{s}");
    }

    fn screen(w: &Welcome) -> String {
        w.render()
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn shows_logo_new_option_and_saved_connections() {
        let w = Welcome::new(vec![item("shopify-database", Server::PostgreSql)]);
        let s = screen(&w);
        assert!(s.starts_with("██████╗  █████╗"), "{s}");
        assert!(s.contains("> + Connect to database/Open a file"), "{s}");
        assert!(s.contains("  ● shop (shopify-database) PostgreSQL"), "{s}");
        assert!(s.contains("    localhost:5432 · username"), "{s}");
        // The box is rectangular.
        let widths: Vec<_> = w.render()[7..13].iter().map(|l| l.text().width()).collect();
        assert!(widths.windows(2).all(|p| p[0] == p[1]), "{widths:?}\n{s}");
    }

    #[test]
    fn dots_use_the_server_color() {
        let w = Welcome::new(vec![
            item("a", Server::PostgreSql),
            item("b", Server::MySql),
            item("c", Server::Sqlite),
        ]);
        let colors: Vec<_> = w
            .render()
            .iter()
            .flat_map(|l| l.0.iter())
            .filter(|(_, t)| t == "●")
            .map(|(s, _)| s.foreground)
            .collect();
        assert_eq!(
            colors,
            [Some(Color::Cyan), Some(Color::Yellow), Some(Color::Purple)]
        );
    }

    #[test]
    fn tags_are_shown_in_their_color() {
        for (tag, color) in [
            (Tag::Local, Color::DarkGray),
            (Tag::Testing, Color::Cyan),
            (Tag::Development, Color::Blue),
            (Tag::Staging, Color::Green),
            (Tag::Production, Color::Red),
        ] {
            let w = Welcome::new(vec![WelcomeItem {
                tag: Some(tag),
                ..item("a", Server::Sqlite)
            }]);
            let label = format!(" [{}]", tag.name());
            let found = w
                .render()
                .iter()
                .flat_map(|l| l.0.iter())
                .find(|(_, t)| *t == label)
                .map(|(s, _)| s.foreground);
            assert_eq!(found, Some(Some(color)), "{label}");
        }
    }

    #[test]
    fn arrows_pick_new_or_saved() {
        let items = vec![item("a", Server::Sqlite), item("b", Server::MySql)];
        assert_eq!(
            feed(&mut Welcome::new(items.clone()), [enter()]),
            Step::Done(WelcomeChoice::New)
        );
        assert_eq!(
            feed(
                &mut Welcome::new(items.clone()),
                [key(KeyCode::Down), enter()]
            ),
            Step::Done(WelcomeChoice::Saved(0))
        );
        // Wraps to the last saved connection.
        assert_eq!(
            feed(&mut Welcome::new(items), [key(KeyCode::Up), enter()]),
            Step::Done(WelcomeChoice::Saved(1))
        );
    }

    #[test]
    fn without_saved_connections_there_is_no_separator() {
        let s = screen(&Welcome::new(vec![]));
        assert!(
            !s.contains("├") && !s.contains("────────────────\n│"),
            "{s}"
        );
        assert_eq!(
            feed(&mut Welcome::new(vec![]), [key(KeyCode::Down), enter()]),
            Step::Done(WelcomeChoice::New)
        );
    }

    #[test]
    fn logo_fades_from_cyan_through_yellow_to_purple() {
        let w = Welcome::new(vec![]);
        let colors: Vec<_> = w.render()[0].0.iter().map(|(s, _)| s.foreground).collect();
        assert_eq!(colors[0], Some(Color::Rgb(0, 200, 230)));
        assert_eq!(gradient_at(0.5), Color::Rgb(255, 200, 0));
        assert_eq!(gradient_at(1.0), Color::Rgb(170, 90, 230));
        assert_ne!(colors[0], colors[colors.len() - 1]);
    }

    #[test]
    fn centers_in_the_terminal() {
        let w = Welcome::new(vec![item("a", Server::Sqlite)]).centered(100, 40);
        let lines = w.render();
        // Vertically: blank rows above, and the content is not taller than the screen.
        let top = lines.iter().take_while(|l| l.text().is_empty()).count();
        assert!(
            top > 5 && lines.len() <= 40,
            "top {top}, len {}",
            lines.len()
        );
        // Horizontally: the box has equal margins on both sides.
        let border = lines
            .iter()
            .find(|l| l.text().contains('┌'))
            .unwrap()
            .text();
        let left = border.chars().take_while(|c| *c == ' ').count();
        let right = 100 - left - border.trim_start().width();
        assert!(left.abs_diff(right) <= 1, "{left} {right}");
        // Logo rows share one margin.
        let logo: Vec<_> = lines
            .iter()
            .filter(|l| l.text().contains('█'))
            .map(|l| l.text().chars().take_while(|c| *c == ' ').count())
            .collect();
        assert!(
            logo.iter().all(|m| *m == logo[0]) && logo[0] > 20,
            "{logo:?}"
        );
    }

    #[test]
    fn e_edits_only_a_saved_connection() {
        let items = vec![item("a", Server::Sqlite)];
        let e = key(KeyCode::Char('e'));
        assert_eq!(feed(&mut Welcome::new(items.clone()), [e]), Step::Continue);
        assert_eq!(
            feed(&mut Welcome::new(items), [key(KeyCode::Down), e]),
            Step::Done(WelcomeChoice::Edit(0))
        );
    }

    #[test]
    fn esc_cancels_and_ctrl_c_quits() {
        assert_eq!(
            feed(&mut Welcome::new(vec![]), [key(KeyCode::Esc)]),
            Step::Cancel
        );
        assert_eq!(
            feed(&mut Welcome::new(vec![]), [ctrl('c')]),
            Step::Done(WelcomeChoice::Quit)
        );
    }
}
