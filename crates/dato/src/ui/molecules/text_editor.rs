//! A text editor: a buffer with its history, undo and suggestions, and the
//! keys that edit it. What a key means beyond editing (running the text, the
//! full-screen toggle...) comes back as an [`Edit`] for the caller to act on.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::suggestion_menu::SuggestionMenu;
use crate::editor::{Kind, candidates};
use crate::tui::session::SchemaCache;
use crate::ui::atoms::{InputHistory, TextBuffer};

/// What the suggestions are drawn from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// SQL: keywords, schemas, tables and columns.
    Sql,
    /// Commands, and what they take: formats, files, databases.
    Commands,
}

/// What a key asks of the owner of the editor.
#[derive(Debug, PartialEq, Eq)]
pub enum Edit {
    /// Nothing more than the edit itself.
    Done,
    /// Run the text.
    Run,
    /// Edit it in `$EDITOR`.
    External,
    /// Toggle the full-screen view.
    Fullscreen,
    /// Clear the results.
    ClearResults,
    /// Esc, with no suggestions to close.
    Escape,
    /// Page up (`false`) or down (`true`) the results.
    Page(bool),
}

/// Edits kept for undo.
const UNDO_KEPT: usize = 200;

pub struct TextEditor {
    pub buffer: TextBuffer,
    pub history: InputHistory,
    pub menu: Option<SuggestionMenu>,
    /// For Ctrl+Z / Ctrl+Y: text and cursor before each edit.
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// The last key typed a character, so the next one joins the same edit.
    typing: bool,
}

impl TextEditor {
    pub fn new(history: InputHistory) -> Self {
        Self {
            buffer: TextBuffer::default(),
            history,
            menu: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
        }
    }

    /// Text pasted into the editor.
    pub fn paste(&mut self, text: &str) {
        self.buffer
            .insert(&text.replace('\r', "").replace('\t', "    "));
        self.menu = None;
    }

    /// Handles a key. `cache` and `scope` decide the suggestions.
    pub fn on_key(&mut self, key: KeyEvent, cache: &SchemaCache, scope: Scope) -> Edit {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // Edits are undone one run of typing at a time.
        let typed = matches!(key.code, KeyCode::Char(_)) && !ctrl && !alt;
        let moves = matches!(
            key.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Esc
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::F(_)
        ) || (ctrl
            && matches!(key.code, KeyCode::Char('a' | 'e' | 'z' | 'y' | 'f' | 'o')));
        if typed {
            if !self.typing || self.buffer.selection().is_some() {
                self.snapshot();
            }
        } else if !moves {
            self.snapshot();
        }
        self.typing = typed;
        match key.code {
            // Shift extends the selection: by character, line, or word with Ctrl/Alt.
            KeyCode::Left if shift && (ctrl || alt) => {
                self.buffer.extend(TextBuffer::word_left);
                self.menu = None;
            }
            KeyCode::Right if shift && (ctrl || alt) => {
                self.buffer.extend(TextBuffer::word_right);
                self.menu = None;
            }
            KeyCode::Left if shift => {
                self.buffer.extend(TextBuffer::left);
                self.menu = None;
            }
            KeyCode::Right if shift => {
                self.buffer.extend(TextBuffer::right);
                self.menu = None;
            }
            KeyCode::Up if shift && !ctrl && !alt => {
                self.buffer.extend(TextBuffer::up);
                self.menu = None;
            }
            KeyCode::Down if shift && !ctrl && !alt => {
                self.buffer.extend(TextBuffer::down);
                self.menu = None;
            }
            KeyCode::Home if shift => {
                self.buffer.extend(TextBuffer::home);
                self.menu = None;
            }
            KeyCode::End if shift => {
                self.buffer.extend(TextBuffer::end);
                self.menu = None;
            }
            KeyCode::Char('a') if alt => {
                self.buffer.select_all();
                self.menu = None;
            }
            KeyCode::Char('z') if ctrl => self.undo_edit(),
            KeyCode::Char('y') if ctrl => self.redo_edit(),
            // Ctrl+D deletes the line, Ctrl+X the whole text; Ctrl+Z undoes both.
            KeyCode::Char('d') if ctrl => {
                self.buffer.delete_line();
                self.menu = None;
            }
            KeyCode::Char('x') if ctrl => {
                self.buffer.clear();
                self.menu = None;
                self.history.reset();
            }
            KeyCode::Char('l') if ctrl => return Edit::ClearResults,
            KeyCode::F(2) => return Edit::Fullscreen,
            KeyCode::F(5) => return Edit::Run,
            KeyCode::Char('f') if ctrl => return Edit::Fullscreen,
            KeyCode::Char('o') if ctrl => return Edit::External,
            KeyCode::Char('j') if ctrl => self.newline(),
            KeyCode::Char('a') if ctrl => self.buffer.home(),
            KeyCode::Char('e') if ctrl => self.buffer.end(),
            KeyCode::Char('k') if ctrl => self.buffer.kill_to_end(),
            KeyCode::Char('u') if ctrl => self.buffer.kill_to_start(),
            KeyCode::Char('w') if ctrl => self.buffer.delete_word_left(),
            // History of statements run, on the keys an editor leaves free.
            KeyCode::Up if ctrl || alt => self.recall(true),
            KeyCode::Down if ctrl || alt => self.recall(false),
            KeyCode::Left if ctrl || alt => {
                self.buffer.word_left();
                self.menu = None;
            }
            KeyCode::Right if ctrl || alt => {
                self.buffer.word_right();
                self.menu = None;
            }
            KeyCode::Char('b') if alt => self.buffer.word_left(),
            KeyCode::Char('f') if alt => self.buffer.word_right(),
            // Enter is a line break, as in any editor; running is a chord.
            KeyCode::Enter if alt || ctrl => return Edit::Run,
            KeyCode::Enter => match self.menu.take() {
                Some(menu) => self.accept(&menu),
                None => self.newline(),
            },
            KeyCode::Esc => {
                if self.buffer.selection().is_some() {
                    self.buffer.clear_selection();
                    self.menu = None;
                } else if self.menu.take().is_none() {
                    return Edit::Escape;
                }
            }
            KeyCode::Tab => match &mut self.menu {
                Some(m) => m.select_next(),
                None => self.refresh_menu(cache, scope, None, true),
            },
            KeyCode::BackTab => {
                if let Some(m) = &mut self.menu {
                    m.select_previous();
                }
            }
            KeyCode::Up => match &mut self.menu {
                Some(m) => m.select_previous(),
                None => self.buffer.up(),
            },
            KeyCode::Down => match &mut self.menu {
                Some(m) => m.select_next(),
                None => self.buffer.down(),
            },
            KeyCode::Left => {
                self.buffer.left();
                self.refresh_menu(cache, scope, None, false);
            }
            KeyCode::Right => {
                self.buffer.right();
                self.refresh_menu(cache, scope, None, false);
            }
            KeyCode::Home => self.buffer.home(),
            KeyCode::End => self.buffer.end(),
            KeyCode::Backspace => {
                self.buffer.backspace();
                self.refresh_menu(cache, scope, None, false);
            }
            KeyCode::Delete => {
                self.buffer.delete();
                self.menu = None;
            }
            KeyCode::PageUp => return Edit::Page(false),
            KeyCode::PageDown => return Edit::Page(true),
            KeyCode::Char(c) if !ctrl && !alt => {
                self.history.reset();
                self.buffer.insert_char(c);
                self.refresh_menu(cache, scope, Some(c), false);
            }
            _ => {}
        }
        Edit::Done
    }

    /// Remembers the text and cursor before an edit.
    fn snapshot(&mut self) {
        let state = (self.buffer.text().to_string(), self.buffer.cursor());
        if self.undo.last().is_some_and(|last| last.0 == state.0) {
            return;
        }
        self.undo.push(state);
        if self.undo.len() > UNDO_KEPT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Remembers the text now, so that loading something else can be undone.
    pub fn checkpoint(&mut self) {
        self.snapshot();
    }

    fn undo_edit(&mut self) {
        if let Some((text, cursor)) = self.undo.pop() {
            self.redo
                .push((self.buffer.text().to_string(), self.buffer.cursor()));
            self.buffer.restore(&text, cursor);
            self.menu = None;
        }
    }

    fn redo_edit(&mut self) {
        if let Some((text, cursor)) = self.redo.pop() {
            self.undo
                .push((self.buffer.text().to_string(), self.buffer.cursor()));
            self.buffer.restore(&text, cursor);
            self.menu = None;
        }
    }

    /// A line break that keeps the indentation of the current line.
    fn newline(&mut self) {
        let before = &self.buffer.text()[..self.buffer.cursor()];
        let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
        let indent: String = line.chars().take_while(|c| *c == ' ').collect();
        self.buffer.insert(&format!("\n{indent}"));
        self.menu = None;
    }

    /// Loads an earlier (`true`) or later entry of the history.
    pub fn recall(&mut self, older: bool) {
        let found = if older {
            let current = self.buffer.text().to_string();
            self.history.older(&current).map(str::to_string)
        } else {
            self.history.newer().map(str::to_string)
        };
        if let Some(text) = found {
            self.buffer.set(&text);
        }
    }

    /// Writes the highlighted suggestion over the fragment being typed.
    pub fn accept(&mut self, menu: &SuggestionMenu) {
        if let Some(value) = menu.selected_value() {
            self.buffer.replace_to_cursor(menu.start, value);
        }
    }

    /// The fragment the suggestions complete.
    pub fn fragment(&self, menu: &SuggestionMenu) -> &str {
        let cursor = self.buffer.cursor();
        &self.buffer.text()[menu.start.min(cursor)..cursor]
    }

    /// Whether `typed`, the fragment ending at the cursor, is already a whole
    /// suggestion: the completer leaves those out, so ask it one character
    /// earlier.
    pub fn is_known_word(&self, cache: &SchemaCache, typed: &str) -> bool {
        let cursor = self.buffer.cursor();
        let text = self.buffer.text();
        let Some((cut, _)) = text[..cursor].char_indices().next_back() else {
            return false;
        };
        candidates(cache, &text[..cut], cut)
            .1
            .iter()
            .any(|c| c.value == typed)
    }

    /// Opens, refreshes or closes the suggestions for the text before the
    /// cursor. Typing opens them for names, `\\`, `.` and the like; a space,
    /// `@`, `/` and `-` only for the formats and file paths that follow.
    pub fn refresh_menu(
        &mut self,
        cache: &SchemaCache,
        scope: Scope,
        typed: Option<char>,
        forced: bool,
    ) {
        let opens = |c: char| c.is_alphanumeric() || "_$.\\ @/-".contains(c);
        if !forced && typed.is_some_and(|c| !opens(c)) {
            self.menu = None;
            return;
        }
        let (start, mut found) = candidates(cache, self.buffer.text(), self.buffer.cursor());
        // The editor suggests SQL and tables; the console, commands.
        let commands = scope == Scope::Commands;
        found.retain(|c| {
            matches!(
                c.kind,
                Kind::Command | Kind::Format | Kind::File | Kind::Folder | Kind::Database
            ) == commands
                || (!commands && c.kind == Kind::Database)
        });
        if !forced {
            if typed == Some(' ') {
                found.retain(|c| c.kind == Kind::Format);
            }
            if self.buffer.text()[..self.buffer.cursor()].ends_with(['@', '/', '-']) {
                found.retain(|c| matches!(c.kind, Kind::File | Kind::Folder));
            }
        }
        let cursor = self.buffer.cursor();
        let typed = &self.buffer.text()[start.min(cursor)..cursor];
        found.sort_by_key(|c| c.value != typed);
        self.menu = (!found.is_empty()).then_some(SuggestionMenu {
            items: found,
            selected: 0,
            start,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(e: &mut TextEditor, code: KeyCode, mods: KeyModifiers) {
        e.on_key(
            KeyEvent::new(code, mods),
            &SchemaCache::default(),
            Scope::Sql,
        );
    }

    #[test]
    fn history_answers_to_ctrl_and_alt() {
        for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let mut history = InputHistory::default();
            history.push("select 1;");
            history.push("select 2;");
            let mut e = TextEditor::new(history);
            press(&mut e, KeyCode::Up, mods);
            assert_eq!(e.buffer.text(), "select 2;");
            press(&mut e, KeyCode::Up, mods);
            assert_eq!(e.buffer.text(), "select 1;");
            press(&mut e, KeyCode::Down, mods);
            assert_eq!(e.buffer.text(), "select 2;");
        }
    }

    #[test]
    fn shift_arrows_select_and_typing_replaces() {
        let mut e = TextEditor::new(InputHistory::default());
        e.buffer.set("select 1");
        for _ in 0..3 {
            press(&mut e, KeyCode::Left, KeyModifiers::SHIFT);
        }
        assert_eq!(e.buffer.selected_text(), Some("t 1"));
        press(&mut e, KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(e.buffer.text(), "selecx");
        // Word-wise with Ctrl+Shift, all with Alt+A, Esc drops it.
        press(
            &mut e,
            KeyCode::Left,
            KeyModifiers::SHIFT | KeyModifiers::CONTROL,
        );
        assert_eq!(e.buffer.selected_text(), Some("selecx"));
        press(&mut e, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(e.buffer.selection(), None);
        press(&mut e, KeyCode::Char('a'), KeyModifiers::ALT);
        assert_eq!(e.buffer.selected_text(), Some("selecx"));
        // Undo gets the text back.
        press(&mut e, KeyCode::Char('q'), KeyModifiers::NONE);
        assert_eq!(e.buffer.text(), "q");
        press(&mut e, KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(e.buffer.text(), "selecx");
    }
}
