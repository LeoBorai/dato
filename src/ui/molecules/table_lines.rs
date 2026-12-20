//! A result as lines: a table's header stays apart so it can stay put, and its
//! body is compact, one block of lines per row, with no frame around it.

use ratatui::text::Line;

use crate::ui::atoms::line_style::{column_ranges, trim_edges};

/// What the results panel shows.
#[derive(Default)]
pub struct TableLines {
    /// The top of a table, which stays in place.
    pub sticky: Vec<Line<'static>>,
    /// Everything else, scrolled.
    pub body: Vec<Line<'static>>,
    /// The row each body line belongs to.
    pub row_at: Vec<Option<usize>>,
    /// Where each column of a table lies, in screen columns: from, to.
    pub cols: Vec<(usize, usize)>,
}

impl TableLines {
    pub fn plain(&mut self, lines: Vec<Line<'static>>) {
        self.row_at.extend(lines.iter().map(|_| None));
        self.body.extend(lines);
    }

    /// A boxed table: the header down to its rule, then the rows without the rules
    /// between them, and no bottom border.
    pub fn table(&mut self, lines: Vec<Line<'static>>) {
        let starts = |l: &Line, c: char| l.spans.first().is_some_and(|s| s.content.starts_with(c));
        let mut row = 0;
        let mut header = true;
        for mut line in lines {
            if header {
                let rule = starts(&line, '╞');
                header = !rule;
                // The frame around the table goes; the lines inside stay.
                if !starts(&line, '┌') {
                    trim_edges(&mut line);
                    if rule {
                        self.cols = column_ranges(&line);
                    }
                    self.sticky.push(line);
                }
            } else if starts(&line, '├') {
                row += 1;
            } else if !starts(&line, '└') {
                trim_edges(&mut line);
                self.row_at.push(Some(row));
                self.body.push(line);
            }
        }
    }
}
