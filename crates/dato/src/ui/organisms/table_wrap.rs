//! Re-flows a boxed table (`ascii` format) to a given width by wrapping the
//! text of its widest cells over several lines.

use unicode_width::UnicodeWidthStr;

use crate::ui::atoms::{clip, visible_width};

/// Whether `text` is a table of the default (boxed) format.
pub fn is_boxed_table(text: &str) -> bool {
    let mut lines = text.lines();
    // The header is a line of names, and in the stacked table one of types too.
    lines.next().is_some_and(|l| l.starts_with('┌')) && lines.take(3).any(|l| l.starts_with('╞'))
}

/// Columns are never narrowed below this (or their own width, if smaller).
const MIN_COLUMN: usize = 8;

/// `text` with cells wrapped so no line is wider than `width`, or as close as
/// the minimum column width allows. `None` when `text` is not a boxed table.
pub fn wrap_table(text: &str, width: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let top: Vec<char> = lines.first()?.chars().collect();
    let fill = *top.get(1)?;
    if top[0] != '┌' {
        return None;
    }
    // Rule characters are one cell wide, so indexes are display columns.
    let bounds: Vec<usize> = (0..top.len()).filter(|&i| top[i] != fill).collect();
    let old: Vec<usize> = bounds
        .windows(2)
        .map(|b| (b[1] - b[0]).saturating_sub(3))
        .collect();
    let new = shrink(&old, width);

    let mut out = String::new();
    for line in &lines {
        if line.starts_with('│') {
            row(line, &bounds, &old, &new, &mut out);
        } else {
            rule(line, &new, &mut out);
        }
    }
    Some(out)
}

/// Narrows the widest columns until the table fits `width`.
fn shrink(old: &[usize], width: usize) -> Vec<usize> {
    let overhead = old.len() * 3 + 1;
    let budget = width.saturating_sub(overhead);
    let mut new = old.to_vec();
    while new.iter().sum::<usize>() > budget {
        let (i, &widest) = new
            .iter()
            .enumerate()
            .max_by_key(|(_, w)| **w)
            .expect("a table has columns");
        if widest <= MIN_COLUMN.min(old[i]) || widest <= MIN_COLUMN {
            break;
        }
        new[i] -= 1;
    }
    new
}

fn rule(line: &str, widths: &[usize], out: &mut String) {
    let chars: Vec<char> = line.chars().collect();
    let (Some(&l), Some(&fill), Some(&r)) = (chars.first(), chars.get(1), chars.last()) else {
        return;
    };
    // The first character after a column that is not the fill.
    let mid = chars
        .iter()
        .skip(1)
        .find(|c| **c != fill)
        .copied()
        .filter(|_| widths.len() > 1)
        .unwrap_or(r);
    out.push(l);
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            out.push(mid);
        }
        out.extend(std::iter::repeat_n(fill, w + 2));
    }
    out.push(r);
    out.push('\n');
}

fn row(line: &str, bounds: &[usize], old: &[usize], new: &[usize], out: &mut String) {
    let cells: Vec<Vec<String>> = old
        .iter()
        .zip(new)
        .enumerate()
        .map(|(i, (&was, &now))| wrap_cell(&clip(line, bounds[i] + 2, was), was, now))
        .collect();
    let height = cells.iter().map(Vec::len).max().unwrap_or(1);
    for n in 0..height {
        let parts: Vec<String> = cells
            .iter()
            .zip(new)
            .map(|(c, &w)| c.get(n).cloned().unwrap_or_else(|| " ".repeat(w)))
            .collect();
        out.push_str(&format!("│ {} │\n", parts.join(" │ ")));
    }
}

/// Without color escapes.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut escape = false;
    for c in s.chars() {
        match (escape, c) {
            (false, '\x1b') => escape = true,
            (false, c) => out.push(c),
            (true, 'm') => escape = false,
            (true, _) => {}
        }
    }
    out
}

fn padded(s: &str, width: usize, right: bool) -> String {
    let gap = " ".repeat(width.saturating_sub(visible_width(s)));
    if right {
        format!("{gap}{s}")
    } else {
        format!("{s}{gap}")
    }
}

/// The lines `cell` (padded to `was` cells) takes in a column `now` cells wide.
fn wrap_cell(cell: &str, was: usize, now: usize) -> Vec<String> {
    let text = plain(cell);
    let lead = text.len() - text.trim_start().len();
    let trail = text.len() - text.trim_end().len();
    if lead == text.len() {
        return vec![" ".repeat(now)];
    }
    let (start, end) = (
        UnicodeWidthStr::width(&text[..lead]),
        was.saturating_sub(UnicodeWidthStr::width(&text[text.len() - trail..])),
    );
    if end - start <= now {
        return vec![padded(&clip(cell, start, end - start), now, lead > trail)];
    }
    (start..end)
        .step_by(now)
        .map(|s| padded(&clip(cell, s, now.min(end - s)), now, false))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "┌────┬──────────────────────────┐\n\
                         │ id │ note                     │\n\
                         ╞════╪══════════════════════════╡\n\
                         │  1 │ abcdefghijklmnopqrstuvwx │\n\
                         ├────┼──────────────────────────┤\n\
                         │  2 │ short                    │\n\
                         └────┴──────────────────────────┘\n";

    #[test]
    fn wraps_the_wide_column() {
        let s = wrap_table(TABLE, 20).unwrap();
        assert!(s.lines().all(|l| visible_width(l) <= 20), "{s}");
        assert!(s.contains("│  1 │ abcdefghijk │"), "{s}");
        assert!(s.contains("│    │ lmnopqrstuv │"), "{s}");
        assert!(s.contains("│  2 │ short       │"), "{s}");
        assert!(s.starts_with("┌────┬─────────────┐"), "{s}");
    }

    #[test]
    fn keeps_a_table_that_fits() {
        assert_eq!(wrap_table(TABLE, 80).unwrap(), TABLE);
    }

    #[test]
    fn ignores_other_text() {
        assert!(wrap_table("a | b", 10).is_none());
    }
}
