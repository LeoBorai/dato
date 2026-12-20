//! The welcome screen: the logo and a modal with the saved connections.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nu_ansi_term::{Color, Style};
use unicode_width::UnicodeWidthStr;

use crate::server::Server;
use crate::store::Tag;
use crate::ui::{Line, Step, Widget, is_cancel, server_color, server_title, tag_color, text_on};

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
    /// Remove the saved connection at this index (already confirmed).
    Delete(usize),
}

/// Saved connections shown at once; the list scrolls past that.
const VISIBLE: usize = 6;

pub struct Welcome {
    items: Vec<WelcomeItem>,
    /// 0 is "Connect to database/Open a file"; `n` is saved connection `n - 1`.
    selected: usize,
    /// The first saved connection shown.
    top: usize,
    /// The saved connection (index into `items`) being asked about removing.
    removing: Option<usize>,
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
            top: 0,
            removing: None,
            size: None,
        }
    }

    /// Centers the screen in a terminal of `columns` x `rows`.
    pub fn centered(mut self, columns: usize, rows: usize) -> Self {
        self.size = Some((columns, rows));
        self
    }

    /// Scrolls the list just enough to show the selected connection.
    fn reveal(&mut self) {
        match self.selected {
            0 => self.top = 0,
            n => {
                let i = n - 1;
                if i < self.top {
                    self.top = i;
                } else if i >= self.top + VISIBLE {
                    self.top = i + 1 - VISIBLE;
                }
            }
        }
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
        // "Are you sure?": `y` removes; any other key keeps the connection.
        if let Some(i) = self.removing.take() {
            return match key.code {
                KeyCode::Char('y' | 'Y') => Step::Done(WelcomeChoice::Delete(i)),
                _ => Step::Continue,
            };
        }
        if is_cancel(&key) {
            return Step::Cancel;
        }
        let n = self.rows();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.selected = (self.selected + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => self.selected = (self.selected + 1) % n,
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(VISIBLE),
            KeyCode::PageDown => self.selected = (self.selected + VISIBLE).min(n - 1),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = n - 1,
            KeyCode::Enter => return Step::Done(self.choice()),
            KeyCode::Char('d') if self.selected > 0 => self.removing = Some(self.selected - 1),
            KeyCode::Char('e') if self.selected > 0 => {
                return Step::Done(WelcomeChoice::Edit(self.selected - 1));
            }
            _ => {}
        }
        self.reveal();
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
            .skip(self.top)
            .take(VISIBLE)
            .flat_map(|(i, item)| {
                let i = i + 1;
                // The connection name and its environment; the second line has the kind.
                let dim = Style::new().fg(Color::DarkGray);
                let mut first = Line::styled(text(i), marker(i));
                first.push(Style::new().fg(server_color(item.server)), "●");
                first.push(text(i), format!(" {}", item.name));
                if let Some(tag) = item.tag {
                    // A badge: the tag's color behind, black or white on it.
                    let bg = tag_color(tag);
                    let badge = Style::new().on(bg).fg(text_on(bg));
                    first.push(Style::new(), " ");
                    first.push(badge, format!(" {} ", tag.name()));
                }
                // The kind leads the second line, in the server's color and
                // not bold even on the selected row; then where and as whom.
                let kind = Style::new().fg(server_color(item.server));
                let place = match &item.endpoint {
                    Some((at, user)) => format!("{at} · {user}"),
                    None => "local file".to_string(),
                };
                let mut second = Line::styled(dim, "    ");
                second.push(kind, server_title(item.server));
                second.push(dim, format!(" ◆ {place}"));
                vec![first, second]
            })
            .collect();
        width = saved
            .iter()
            .map(|l| l.text().width())
            .fold(width, usize::max);
        if !saved.is_empty() {
            let more = |n: usize, arrow: &str| {
                let text = if n > 0 {
                    format!("  {arrow} {n} more")
                } else {
                    String::new()
                };
                Line::styled(border, text)
            };
            let scrolls = self.items.len() > VISIBLE;
            rows.push(Line::styled(border, "─".repeat(width)));
            if scrolls {
                rows.push(more(self.top, "↑"));
            }
            rows.extend(saved);
            if scrolls {
                let below = self.items.len().saturating_sub(self.top + VISIBLE);
                rows.push(more(below, "↓"));
            }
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
        let hint = match self.removing.and_then(|i| self.items.get(i)) {
            Some(item) => vec![Line::styled(
                Style::new().bold().fg(Color::Red),
                format!(
                    "Remove \"{}\"? Press y to remove it, any other key to keep it",
                    item.name
                ),
            )],
            None => vec![Line::styled(
                border,
                "Up/Down to choose, Enter to select, e to edit, d to remove, Esc for an empty shell, Ctrl+C to quit",
            )],
        };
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
        }
    }

    fn many(n: usize) -> Welcome {
        Welcome::new(
            (0..n)
                .map(|i| WelcomeItem {
                    database: format!("db{i}"),
                    ..item(&format!("db{i}"), Server::Sqlite)
                })
                .collect(),
        )
    }

    #[test]
    fn shows_six_connections_and_scrolls_to_the_selected_one() {
        let mut w = many(10);
        let s = screen(&w);
        assert!(
            s.contains("db0") && s.contains("db5") && !s.contains("db6"),
            "{s}"
        );
        assert!(s.contains("↓ 4 more") && !s.contains("↑"), "{s}");
        // Down through the sixth stays; the seventh scrolls by one.
        feed(&mut w, std::iter::repeat_n(key(KeyCode::Down), 6));
        assert!(screen(&w).contains("db5") && !screen(&w).contains("↑"));
        feed(&mut w, [key(KeyCode::Down)]);
        let s = screen(&w);
        assert!(
            s.contains("↑ 1 more") && s.contains("db6") && !s.contains("db0"),
            "{s}"
        );
        assert!(s.contains("> ● db6"), "{s}");
        // Wrapping around to the end shows the last six.
        let mut w = many(10);
        feed(&mut w, [key(KeyCode::Up)]);
        let s = screen(&w);
        assert!(
            s.contains("> ● db9") && s.contains("db4") && !s.contains("db3"),
            "{s}"
        );
        assert!(s.contains("↑ 4 more") && !s.contains("↓"), "{s}");
        // And back to the top.
        feed(&mut w, [key(KeyCode::Down)]);
        assert!(screen(&w).contains("> + Connect") && screen(&w).contains("db0"));
        assert_eq!(
            feed(
                &mut many(10),
                [key(KeyCode::PageDown), key(KeyCode::PageDown), enter()]
            ),
            Step::Done(WelcomeChoice::Saved(9))
        );
    }

    #[test]
    fn six_or_fewer_connections_do_not_scroll() {
        let s = screen(&many(6));
        assert!(s.contains("db5") && !s.contains("more"), "{s}");
    }

    #[test]
    fn the_kind_leads_the_second_line_in_its_color_and_not_bold() {
        let w = Welcome::new(vec![WelcomeItem {
            tag: Some(Tag::Production),
            ..item("a", Server::Sqlite)
        }]);
        let s = screen(&w);
        assert!(s.contains("● a  production "), "{s}");
        assert!(s.contains("    SQLite ◆ localhost:5432"), "{s}");
        let rows = w.render();
        let line = rows.iter().find(|l| l.text().contains("SQLite")).unwrap();
        let (style, _) = line.0.iter().find(|(_, t)| t.contains("SQLite")).unwrap();
        assert!(!style.is_bold);
        assert_eq!(style.foreground, Some(server_color(Server::Sqlite)));
    }

    #[test]
    fn no_parentheses_after_the_name() {
        let s = screen(&Welcome::new(vec![item("a", Server::Sqlite)]));
        assert!(
            s.contains("● a ") && !s.contains("(shop)") && !s.contains('('),
            "{s}"
        );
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
        assert!(s.contains("  ● shopify-database"), "{s}");
        assert!(
            s.contains("    PostgreSQL ◆ localhost:5432 · username"),
            "{s}"
        );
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
            let label = format!(" {} ", tag.name());
            let found = w
                .render()
                .iter()
                .flat_map(|l| l.0.iter())
                .find(|(_, t)| *t == label)
                .map(|(s, _)| (s.background, s.foreground));
            // The tag's color behind; text black or white by contrast.
            assert_eq!(found, Some((Some(color), Some(text_on(color)))), "{label}");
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
    fn d_asks_before_removing_a_saved_connection() {
        let items = vec![item("a", Server::Sqlite), item("b", Server::MySql)];
        let d = key(KeyCode::Char('d'));
        let y = key(KeyCode::Char('y'));
        // Not on "Connect to database".
        let mut w = Welcome::new(items.clone());
        feed(&mut w, [d]);
        assert!(!screen(&w).contains("Remove"));
        // The question names the connection; `y` confirms.
        let mut w = Welcome::new(items.clone());
        feed(&mut w, [key(KeyCode::Down), key(KeyCode::Down), d]);
        assert!(screen(&w).contains("Remove \"b\"?"), "{}", screen(&w));
        assert_eq!(feed(&mut w, [y]), Step::Done(WelcomeChoice::Delete(1)));
        // Anything else keeps it, Esc included, and the screen stays.
        for other in [key(KeyCode::Char('n')), key(KeyCode::Esc), enter()] {
            let mut w = Welcome::new(items.clone());
            feed(&mut w, [key(KeyCode::Down), d]);
            assert_eq!(feed(&mut w, [other]), Step::Continue);
            assert!(!screen(&w).contains("Remove"));
        }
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
