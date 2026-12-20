//! The query being typed: text with a cursor, edited by character.

use unicode_width::UnicodeWidthStr;

#[derive(Debug, Default, Clone)]
pub struct TextBuffer {
    text: String,
    /// Byte offset of the cursor, always on a character boundary.
    cursor: usize,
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

    /// Puts back a text and cursor taken earlier.
    pub fn restore(&mut self, text: &str, cursor: usize) {
        self.text = text.to_string();
        self.cursor = cursor.min(self.text.len());
        while !self.text.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    /// Replaces everything; the cursor goes to the end.
    pub fn set(&mut self, text: &str) {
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

    pub fn insert(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    pub fn insert_char(&mut self, c: char) {
        self.insert(c.encode_utf8(&mut [0; 4]));
    }

    /// Replaces `start..cursor` with `s`.
    pub fn replace_to_cursor(&mut self, start: usize, s: &str) {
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
        let start = self.prev_boundary();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn delete(&mut self) {
        let end = self.next_boundary();
        self.text.replace_range(self.cursor..end, "");
    }

    pub fn left(&mut self) {
        self.cursor = self.prev_boundary();
    }

    pub fn right(&mut self) {
        self.cursor = self.next_boundary();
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
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    pub fn word_left(&mut self) {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end_matches(|c: char| !is_word(c));
        let start = trimmed.trim_end_matches(is_word).len();
        self.cursor = start;
    }

    pub fn word_right(&mut self) {
        let after = &self.text[self.cursor..];
        let skipped = after.len() - after.trim_start_matches(|c: char| !is_word(c)).len();
        let rest = &after[skipped..];
        let word = rest.len() - rest.trim_start_matches(is_word).len();
        self.cursor += skipped + word;
    }

    pub fn delete_word_left(&mut self) {
        let end = self.cursor;
        self.word_left();
        self.text.replace_range(self.cursor..end, "");
    }

    /// Ctrl-K: to the end of the line (or the line break itself at its end).
    pub fn kill_to_end(&mut self) {
        let mut end = self.line_end();
        if end == self.cursor && end < self.text.len() {
            end += 1;
        }
        self.text.replace_range(self.cursor..end, "");
    }

    /// Ctrl-U: to the start of the line.
    pub fn kill_to_start(&mut self) {
        let start = self.line_start();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Moves to the same display column of the previous line.
    pub fn up(&mut self) {
        let (row, col) = self.position();
        if row > 0 {
            self.to(row - 1, col);
        }
    }

    pub fn down(&mut self) {
        let (row, col) = self.position();
        self.to(row + 1, col);
    }

    fn to(&mut self, row: usize, col: usize) {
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
                self.cursor = offset + at;
                return;
            }
            offset += line.len() + 1;
        }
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
}
