//! The progress bar of `\import` and `\export`, redrawn in place on stderr.

use std::io::{IsTerminal, Write};

use crate::import::Progress;

/// Widest the bar itself gets, in cells.
const BAR: usize = 30;
/// Assumed when the terminal does not tell its width.
const COLUMNS: usize = 80;

/// Draws nothing unless stderr is a terminal.
#[derive(Default)]
pub struct Bar {
    /// The line on screen, so it is written only when it changes.
    shown: String,
}

/// `[#####-----]  50% 500/1000 rows`, shortened to fit `columns`.
fn line(done: usize, total: usize, unit: &str, columns: usize) -> String {
    let ratio = |of: usize| (done.min(total) * of).checked_div(total).unwrap_or(of);
    let counts = format!("{:>3}% {done}/{total} {unit}", ratio(100));
    // The brackets, a space, and the last column left free so nothing wraps.
    let width = columns.saturating_sub(counts.len() + 4).min(BAR);
    if width == 0 {
        return counts.chars().take(columns.saturating_sub(1)).collect();
    }
    let filled = ratio(width);
    format!(
        "[{}{}] {counts}",
        "#".repeat(filled),
        "-".repeat(width - filled)
    )
}

impl Bar {
    fn draw(&mut self, text: String) {
        let mut err = std::io::stderr();
        if !err.is_terminal() || text == self.shown {
            return;
        }
        // Back to the first column, write, and erase what is left of the old line.
        let _ = write!(err, "\r{text}\x1b[K");
        let _ = err.flush();
        self.shown = text;
    }
}

impl Progress for Bar {
    fn reading(&mut self) {
        self.draw("Reading file...".into());
    }

    fn advance(&mut self, done: usize, total: usize, unit: &str) {
        let columns = crossterm::terminal::size().map_or(COLUMNS, |(c, _)| c.into());
        self.draw(line(done, total, unit, columns));
    }

    fn clear(&mut self) {
        if !std::mem::take(&mut self.shown).is_empty() {
            let mut err = std::io::stderr();
            let _ = write!(err, "\r\x1b[K");
            let _ = err.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_fills_and_fits_the_terminal() {
        assert_eq!(
            line(500, 1000, "rows", 80),
            format!("[{}{}]  50% 500/1000 rows", "#".repeat(15), "-".repeat(15))
        );
        assert!(line(1000, 1000, "rows", 80).starts_with(&format!("[{}]", "#".repeat(30))));
        assert!(line(0, 0, "rows", 80).contains("100% 0/0"));
        for columns in [1, 10, 25, 40] {
            assert!(line(7, 9, "statements", columns).len() < columns.max(2));
        }
    }
}
