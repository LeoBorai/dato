//! The query being typed: text with a cursor, edited by character.

use unicode_width::UnicodeWidthStr;

#[derive(Debug, Default, Clone)]
pub struct TextBuffer {
    text: String,
    /// Byte offset of the cursor, always on a character boundary.
    cursor: usize,
    /// Where a selection started; the selection runs from here to the cursor.
    anchor: Option<usize>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl TextBuffer {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The selected byte range, `None` when nothing (or nothing more than the
    /// cursor) is selected.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }

    /// The selected text.
    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|(s, e)| &self.text[s..e])
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    /// Runs the movement `f` keeping a selection that started where the cursor
    /// was (or still starts where it did).
    pub fn extend(&mut self, f: impl FnOnce(&mut Self)) {
        let anchor = self.anchor.unwrap_or(self.cursor);
        self.anchor = None;
        f(self);
        self.anchor = Some(anchor);
    }

    /// Moves the cursor to byte offset `at` (the nearest character boundary
    /// before it), selecting from where it was when `select`.
    pub fn move_to(&mut self, at: usize, select: bool) {
        let mut at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        let anchor = self.anchor.unwrap_or(self.cursor);
        self.cursor = at;
        self.anchor = select.then_some(anchor);
    }

    /// Removes the selection. Returns whether there was one.
    pub fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.text.replace_range(start..end, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    /// Puts back a text and cursor taken earlier.
    pub fn restore(&mut self, text: &str, cursor: usize) {
        self.anchor = None;
        self.text = text.to_string();
        self.cursor = cursor.min(self.text.len());
        while !self.text.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.text.clear();
        self.cursor = 0;
    }

    /// Replaces everything; the cursor goes to the end.
    pub fn set(&mut self, text: &str) {
        self.anchor = None;
        self.text = text.to_string();
        self.cursor = self.text.len();
    }

    /// `(row, display column)` of the cursor.
    pub fn position(&self) -> (usize, usize) {
        let before = &self.text[..self.cursor];
        let row = before.matches('\n').count();
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        (row, UnicodeWidthStr::width(&before[start..]))
    }

    /// Inserts `s`, in place of the selection when there is one.
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    pub fn insert_char(&mut self, c: char) {
        self.insert(c.encode_utf8(&mut [0; 4]));
    }

    /// Replaces `start..cursor` with `s`.
    pub fn replace_to_cursor(&mut self, start: usize, s: &str) {
        self.anchor = None;
        let start = start.min(self.cursor);
        self.text.replace_range(start..self.cursor, s);
        self.cursor = start + s.len();
    }

    fn prev_boundary(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self) -> usize {
        self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        let start = self.prev_boundary();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        let end = self.next_boundary();
        self.text.replace_range(self.cursor..end, "");
    }

    /// Left one character; with a selection, to its start.
    pub fn left(&mut self) {
        match self.selection() {
            Some((start, _)) => self.cursor = start,
            None => self.cursor = self.prev_boundary(),
        }
        self.anchor = None;
    }

    /// Right one character; with a selection, to its end.
    pub fn right(&mut self) {
        match self.selection() {
            Some((_, end)) => self.cursor = end,
            None => self.cursor = self.next_boundary(),
        }
        self.anchor = None;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i)
    }

    /// Removes the line the cursor is on, with its line break. The cursor
    /// lands on the same column of the line that takes its place.
    pub fn delete_line(&mut self) {
        self.anchor = None;
        let (row, col) = self.position();
        let start = self.line_start();
        let end = self.line_end();
        if end < self.text.len() {
            self.text.replace_range(start..=end, "");
            self.cursor = start;
            self.to(row, col);
        } else if start > 0 {
            // The last line: its break goes with it, and the cursor moves up.
            self.text.replace_range(start - 1..end, "");
            self.cursor = start - 1;
            self.to(row - 1, col);
        } else {
            self.clear();
        }
    }

    pub fn home(&mut self) {
        self.anchor = None;
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.anchor = None;
        self.cursor = self.line_end();
    }

    pub fn word_left(&mut self) {
        self.anchor = None;
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end_matches(|c: char| !is_word(c));
        let start = trimmed.trim_end_matches(is_word).len();
        self.cursor = start;
    }

    pub fn word_right(&mut self) {
        self.anchor = None;
        let after = &self.text[self.cursor..];
        let skipped = after.len() - after.trim_start_matches(|c: char| !is_word(c)).len();
        let rest = &after[skipped..];
        let word = rest.len() - rest.trim_start_matches(is_word).len();
        self.cursor += skipped + word;
    }

    pub fn delete_word_left(&mut self) {
        if self.delete_selection() {
            return;
        }
        let end = self.cursor;
        self.word_left();
        self.text.replace_range(self.cursor..end, "");
    }

    /// Ctrl-K: to the end of the line (or the line break itself at its end).
    pub fn kill_to_end(&mut self) {
        self.anchor = None;
        let mut end = self.line_end();
        if end == self.cursor && end < self.text.len() {
            end += 1;
        }
        self.text.replace_range(self.cursor..end, "");
    }

    /// Ctrl-U: to the start of the line.
    pub fn kill_to_start(&mut self) {
        self.anchor = None;
        let start = self.line_start();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Moves to the same display column of the previous line.
    pub fn up(&mut self) {
        self.anchor = None;
        let (row, col) = self.position();
        if row > 0 {
            self.to(row - 1, col);
        }
    }

    pub fn down(&mut self) {
        self.anchor = None;
        let (row, col) = self.position();
        self.to(row + 1, col);
    }

    fn to(&mut self, row: usize, col: usize) {
        // Past the last line there is nowhere to go.
        if row < self.text.split('\n').count() {
            self.cursor = self.offset_at(row, col);
        }
    }

    /// The byte offset of display column `col` in line `row`; the end of the
    /// line when it is shorter, the end of the text past the last line.
    pub fn offset_at(&self, row: usize, col: usize) -> usize {
        let mut offset = 0;
        for (i, line) in self.text.split('\n').enumerate() {
            if i == row {
                let mut width = 0;
                let mut at = line.len();
                for (b, c) in line.char_indices() {
                    let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    if width + w > col {
                        at = b;
                        break;
                    }
                    width += w;
                }
                return offset + at;
            }
            offset += line.len() + 1;
        }
        self.text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(text: &str) -> TextBuffer {
        let mut b = TextBuffer::default();
        b.set(text);
        b
    }

    #[test]
    fn edits_around_the_cursor() {
        let mut b = buf("héllo");
        b.left();
        b.backspace();
        assert_eq!(b.text(), "hélo");
        b.insert("L");
        assert_eq!(b.text(), "hélLo");
        b.home();
        b.delete();
        assert_eq!(b.text(), "élLo");
    }

    #[test]
    fn moves_between_lines_keeping_the_column() {
        let mut b = buf("select a,\nb,\nc from t");
        assert_eq!(b.position(), (2, 8));
        b.up();
        assert_eq!(b.position(), (1, 2));
        b.up();
        assert_eq!(b.position(), (0, 2));
        b.down();
        b.down();
        assert_eq!(b.position(), (2, 2));
    }

    #[test]
    fn words_and_kills() {
        let mut b = buf("select  name from");
        b.word_left();
        assert_eq!(&b.text()[b.cursor()..], "from");
        b.word_left();
        assert_eq!(&b.text()[b.cursor()..], "name from");
        b.word_right();
        assert_eq!(&b.text()[b.cursor()..], " from");
        b.kill_to_end();
        assert_eq!(b.text(), "select  name");
        b.kill_to_start();
        assert_eq!(b.text(), "");
    }

    #[test]
    fn deletes_the_current_line() {
        let mut b = buf("one\ntwo\nthree");
        b.up();
        b.delete_line();
        assert_eq!((b.text(), b.position()), ("one\nthree", (1, 3)));
        b.delete_line();
        assert_eq!((b.text(), b.position()), ("one", (0, 3)));
        b.delete_line();
        assert_eq!(b.text(), "");
        b.delete_line();
        assert_eq!(b.text(), "");
        let mut b = buf("a\nb");
        b.up();
        b.delete_line();
        assert_eq!(b.text(), "b");
    }

    #[test]
    fn restores_an_earlier_state() {
        let mut b = buf("héllo");
        b.restore("select", 3);
        assert_eq!((b.text(), b.cursor()), ("select", 3));
        b.restore("é", 1);
        assert_eq!(b.cursor(), 0);
    }

    #[test]
    fn replaces_the_fragment_before_the_cursor() {
        let mut b = buf("select na");
        b.replace_to_cursor(7, "name");
        assert_eq!(b.text(), "select name");
        assert_eq!(b.cursor(), 11);
    }

    #[test]
    fn selection_extends_and_edits_replace_it() {
        let mut b = buf("select 1; select 2");
        b.home();
        b.extend(TextBuffer::word_right);
        assert_eq!(b.selected_text(), Some("select"));
        b.extend(TextBuffer::right);
        assert_eq!(b.selected_text(), Some("select "));
        // Typing replaces it.
        b.insert("x ");
        assert_eq!((b.text(), b.selected_text()), ("x 1; select 2", None));
        // Backspace removes it; an empty selection is none.
        b.select_all();
        assert_eq!(b.selected_text(), Some("x 1; select 2"));
        b.backspace();
        assert_eq!(b.text(), "");
        let mut b = buf("abc");
        b.extend(|b| b.left());
        b.extend(|b| b.right());
        assert_eq!(b.selection(), None);
    }

    #[test]
    fn plain_moves_drop_the_selection() {
        let mut b = buf("abcd");
        b.extend(TextBuffer::left);
        b.extend(TextBuffer::left);
        assert_eq!(b.selected_text(), Some("cd"));
        // Left goes to the start of the selection, right to its end.
        b.left();
        assert_eq!((b.selected_text(), b.cursor()), (None, 2));
        b.extend(TextBuffer::right);
        b.right();
        assert_eq!(b.cursor(), 3);
        // Mouse: move_to selects from where the cursor was.
        b.move_to(0, false);
        b.move_to(3, true);
        assert_eq!(b.selected_text(), Some("abc"));
        assert_eq!(b.offset_at(0, 2), 2);
    }
}
