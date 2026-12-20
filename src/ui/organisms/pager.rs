//! Shows output wider (or taller) than the terminal in a scrollable viewport
//! with a status line, instead of letting the terminal wrap it.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nu_ansi_term::{Color, Style};

use super::table_wrap::wrap_table;
use crate::ui::atoms::{Viewport, clip};
use crate::ui::{Line, Step, Widget};

/// Whether `text` has a line wider than `columns` terminal cells.
pub fn too_wide(text: &str, columns: usize) -> bool {
    text.lines()
        .any(|l| crate::ui::atoms::visible_width(l) > columns)
}

/// Whether `text` has more lines than fit above the status line and prompt.
pub fn too_tall(text: &str, rows: usize) -> bool {
    text.lines().count() > rows.saturating_sub(2)
}

/// Lines of a boxed table that stay pinned: top border, header, separator.
const TABLE_HEAD: usize = 3;

fn is_boxed_table(text: &str) -> bool {
    let mut lines = text.lines();
    lines.next().is_some_and(|l| l.starts_with('┌'))
        && lines.nth(1).is_some_and(|l| l.starts_with('╞'))
}

/// Which neighboring page of rows was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTurn {
    Previous,
    Next,
}

pub struct Pager<'a> {
    view: Viewport,
    /// The table as rendered, kept to wrap and unwrap it.
    text: String,
    wrapped: bool,
    columns: usize,
    rows: usize,
    paging: Option<Paging<'a>>,
}

/// Reads another page: its text and summary, `None` when there is none.
type Turn<'a> = Box<dyn FnMut(PageTurn) -> Result<Option<(String, String)>, String> + 'a>;

struct Paging<'a> {
    summary: String,
    /// Whether there is more than one page.
    keys: bool,
    turn: Turn<'a>,
    error: Option<String>,
}

impl<'a> Pager<'a> {
    /// A pager for `text` on a terminal of `columns` x `rows`. One row is kept
    /// for the status line and one so the prompt stays on screen.
    pub fn new(text: &str, columns: usize, rows: usize) -> Self {
        let (view, width) = Self::view(text, columns, rows, false);
        Self {
            view,
            text: text.to_string(),
            wrapped: false,
            columns: width,
            rows,
            paging: None,
        }
    }

    /// A viewport over `text`, wrapped to the terminal when `wrap`, and the
    /// width it shows.
    fn view(text: &str, columns: usize, rows: usize, wrap: bool) -> (Viewport, usize) {
        // One cell less than the terminal so a full line never auto-wraps.
        let width = columns.saturating_sub(1).max(1);
        let wrapped = if wrap { wrap_table(text, width) } else { None };
        let text = wrapped.as_deref().unwrap_or(text);
        let lines = text.lines().count();
        let height = lines.min(rows.saturating_sub(2)).max(1);
        let mut view = Viewport::new(text, width, height);
        if is_boxed_table(text) {
            view = view.pin(TABLE_HEAD);
        }
        (view, width)
    }

    /// Lays the text out again for a `columns` x `rows` terminal, keeping the
    /// scroll position.
    fn resize(&mut self, columns: usize, rows: usize) {
        let (left, top) = self.view.position();
        let (view, width) = Self::view(&self.text, columns, rows, self.wrapped);
        self.view = view;
        self.columns = width;
        self.rows = rows;
        self.view.scroll_to(left);
        self.view.scroll_top_to(top);
    }

    fn toggle_wrap(&mut self) {
        if !is_boxed_table(&self.text) {
            return;
        }
        self.wrapped = !self.wrapped;
        self.view = Self::view(&self.text, self.columns + 1, self.rows, self.wrapped).0;
    }

    /// Shows `summary` in the status line and, when `keys`, reads other pages
    /// with `turn` on Ctrl+Left/Right.
    pub fn paged(
        mut self,
        summary: String,
        keys: bool,
        turn: impl FnMut(PageTurn) -> Result<Option<(String, String)>, String> + 'a,
    ) -> Self {
        self.paging = Some(Paging {
            summary,
            keys,
            turn: Box::new(turn),
            error: None,
        });
        self
    }

    fn turn(&mut self, direction: PageTurn) {
        let Some(paging) = &mut self.paging else {
            return;
        };
        match (paging.turn)(direction) {
            Ok(Some((text, summary))) => {
                paging.summary = summary;
                paging.error = None;
                // Same columns stay in view; rows start at the top.
                let left = self.view.columns().0 - 1;
                self.view = Self::view(&text, self.columns + 1, self.rows, self.wrapped).0;
                self.text = text;
                self.view.scroll_to(left);
            }
            Ok(None) => {}
            Err(e) => paging.error = Some(e),
        }
    }

    fn status(&self) -> Line {
        let (c1, c2, ct) = self.view.columns();
        let mut parts = vec![format!("cols {c1}-{c2} of {ct}")];
        if self.view.can_scroll_vertically() {
            let (r1, r2, rt) = self.view.rows();
            parts.push(format!("lines {r1}-{r2} of {rt}"));
        }
        let mut keys = Vec::new();
        if is_boxed_table(&self.text) {
            keys.push(if self.wrapped { "w unwrap" } else { "w wrap" });
        }
        if self.view.can_scroll_horizontally() {
            keys.push("Left/Right scroll");
        }
        if self.view.can_scroll_vertically() {
            keys.push("Up/Down");
        }
        let mut sections = Vec::new();
        if !keys.is_empty() {
            sections.push(keys.join(", "));
        }
        if let Some(paging) = &self.paging {
            sections.push(paging.summary.clone());
            if let Some(e) = &paging.error {
                sections.push(format!("error: {}", e.replace('\n', " ")));
            }
            if paging.keys {
                sections.push("Ctrl+Left/Right page".into());
            }
        }
        sections.push("q to close".into());
        // Without paging, `q` is listed with the other keys.
        let separator = if self.paging.is_some() { " | " } else { ", " };
        let text = format!("-- {} -- {}", parts.join(", "), sections.join(separator));
        // Page turns redraw the frame, which a wrapped status line would break.
        let text = match self.paging {
            Some(_) => clip(&text, 0, self.columns),
            None => text,
        };
        Line::styled(Style::new().fg(Color::DarkGray), text)
    }
}

impl Widget for Pager<'_> {
    type Output = ();

    fn on_key(&mut self, key: KeyEvent) -> Step<()> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Left => {
                    self.turn(PageTurn::Previous);
                    return Step::Continue;
                }
                KeyCode::Right => {
                    self.turn(PageTurn::Next);
                    return Step::Continue;
                }
                _ => {}
            }
        }
        if key.code == KeyCode::Char('w') && !key.modifiers.contains(KeyModifiers::CONTROL) {
            self.toggle_wrap();
            return Step::Continue;
        }
        self.view.on_key(key)
    }

    fn fullscreen(&self) -> bool {
        true
    }

    fn on_resize(&mut self, columns: u16, rows: u16) {
        self.resize(usize::from(columns), usize::from(rows));
    }

    fn render(&self) -> Vec<Line> {
        let mut out = self.view.render();
        out.push(self.status());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_keys::{feed, key};

    #[test]
    fn width_check() {
        assert!(too_wide("short\n0123456789", 9));
        assert!(!too_wide("short\n0123456789", 10));
        // Display width, not bytes.
        assert!(!too_wide("日本", 4));
        assert!(too_wide("日本", 3));
    }

    #[test]
    fn clips_to_terminal_and_scrolls_right() {
        let table = "+------+------+------+\n| aaaa | bbbb | cccc |\n+------+------+------+";
        let p = Pager::new(table, 40, 24);
        assert!(p.render()[3].text().starts_with("-- cols 1-22 of 22 -- q"));
        let mut p = Pager::new(table, 12, 24);
        let lines: Vec<_> = p.render().iter().map(Line::text).collect();
        assert_eq!(lines[1], "| aaaa | bb");
        assert!(lines[3].contains("cols 1-11 of 22") && lines[3].contains("Left/Right"));
        assert!(!lines[3].contains("Up/Down"));
        assert_eq!(lines.len(), 4);

        feed(&mut p, [key(KeyCode::Right)]);
        assert_eq!(p.render()[1].text(), " bbbb | ccc");
        assert_eq!(feed(&mut p, [key(KeyCode::Char('q'))]), Step::Done(()));
    }

    #[test]
    fn ctrl_arrows_turn_pages() {
        let ctrl = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
        let wide = "x".repeat(100);
        let mut asked = Vec::new();
        let mut p = Pager::new(&wide, 90, 24).paged("showing 2 out of 4 rows".into(), true, |t| {
            asked.push(t);
            Ok((t == PageTurn::Next).then(|| ("page two".into(), "showing 3-4".into())))
        });
        let status = |p: &Pager| p.render().last().unwrap().text();
        assert_eq!(
            status(&p),
            "-- cols 1-89 of 100 -- Left/Right scroll | showing 2 out of 4 rows | Ctrl+Left/Right page"
        );
        feed(&mut p, [ctrl(KeyCode::Left)]);
        assert!(status(&p).contains("showing 2 out of 4"));
        feed(&mut p, [ctrl(KeyCode::Right)]);
        assert_eq!(p.render()[0].text(), "page two");
        assert!(status(&p).contains("showing 3-4"));
        drop(p);
        assert_eq!(asked, [PageTurn::Previous, PageTurn::Next]);
    }

    #[test]
    fn w_wraps_a_wide_table_and_unwraps_it() {
        let table = "┌────┬──────────────────────────┐\n\
                     │ id │ note                     │\n\
                     ╞════╪══════════════════════════╡\n\
                     │  1 │ abcdefghijklmnopqrstuvwx │\n\
                     └────┴──────────────────────────┘\n";
        let mut p = Pager::new(table, 20, 24);
        assert!(p.view.can_scroll_horizontally());
        assert!(p.status().text().contains("w wrap"));
        feed(&mut p, [key(KeyCode::Char('w'))]);
        assert!(!p.view.can_scroll_horizontally());
        assert!(p.status().text().contains("w unwrap"));
        assert_eq!(p.render()[4].text(), "│    │ klmnopqrst │");
        feed(&mut p, [key(KeyCode::Char('w'))]);
        assert!(p.view.can_scroll_horizontally());
    }

    #[test]
    fn resize_relays_out_and_keeps_position() {
        let wide = "x".repeat(100);
        let mut p = Pager::new(&wide, 40, 24);
        feed(&mut p, [key(KeyCode::Right)]);
        p.on_resize(30, 24);
        assert_eq!(p.view.position(), (8, 0));
        assert_eq!(p.render()[0].text().len(), 29);
    }

    #[test]
    fn tall_check() {
        let text = "a\nb\nc";
        assert!(too_tall(text, 4));
        assert!(!too_tall(text, 5));
    }

    #[test]
    fn table_header_stays_pinned() {
        let mut text = String::from("┌──┐\n│ n│\n╞══╡\n");
        for i in 0..20 {
            text.push_str(&format!("│{i:>2}│\n"));
        }
        let mut p = Pager::new(&text, 20, 8);
        feed(&mut p, [key(KeyCode::PageDown)]);
        let lines: Vec<_> = p.render().iter().map(Line::text).collect();
        assert_eq!(&lines[..3], ["┌──┐", "│ n│", "╞══╡"]);
        assert!(lines[3].starts_with("│ 3"), "{lines:?}");
    }

    #[test]
    fn tall_output_fits_the_terminal() {
        let text = (0..100)
            .map(|i| format!("{i:>30}"))
            .collect::<Vec<_>>()
            .join("\n");
        let p = Pager::new(&text, 20, 10);
        let lines = p.render();
        // 8 content lines + status, leaving a row for the prompt.
        assert_eq!(lines.len(), 9);
        assert!(lines[8].text().contains("lines 1-8 of 100"));
    }
}
