//! The completion menu: reedline's `ColumnarMenu`, but silent when nothing matches.
//!
//! The menu opens as the user types, so most keystrokes will have no
//! suggestions. `ColumnarMenu` would draw "NO RECORDS FOUND" each time.

use reedline::{
    ColumnarMenu, Completer, Editor, Menu, MenuEvent, MenuSettings, Painter, Suggestion,
};

pub struct QuietMenu {
    inner: ColumnarMenu,
    /// The cursor sits above more lines. Reedline erases everything under the
    /// cursor row to draw a menu, so the menu stays hidden to keep that text.
    covers_text: bool,
}

impl QuietMenu {
    pub fn new(inner: ColumnarMenu) -> Self {
        Self {
            inner,
            covers_text: false,
        }
    }

    fn empty(&self) -> bool {
        self.covers_text || self.inner.get_values().is_empty()
    }

    fn track(&mut self, editor: &Editor) {
        let buffer = editor.get_buffer();
        let at = editor.line_buffer().insertion_point().min(buffer.len());
        self.covers_text = buffer[at..].contains('\n');
    }
}

impl Menu for QuietMenu {
    fn settings(&self) -> &MenuSettings {
        self.inner.settings()
    }

    /// Without suggestions the menu draws nothing, so it must not take over
    /// the prompt indicator either.
    fn is_visible(&self) -> bool {
        self.inner.is_visible() && !self.empty()
    }

    fn is_active(&self) -> bool {
        self.inner.is_active() && !self.covers_text
    }

    fn set_active(&mut self, active: bool) {
        self.inner.set_active(active);
    }

    fn clear_input(&mut self) {
        self.inner.clear_input();
    }

    fn on_activate(&mut self) {
        self.inner.on_activate();
    }

    fn on_deactivate(&mut self) {
        self.inner.on_deactivate();
    }

    fn menu_event(&mut self, event: MenuEvent) {
        self.inner.menu_event(event);
    }

    fn can_quick_complete(&self) -> bool {
        self.inner.can_quick_complete()
    }

    fn can_partially_complete(
        &mut self,
        values_updated: bool,
        editor: &mut Editor,
        completer: &mut dyn Completer,
    ) -> bool {
        self.track(editor);
        self.inner
            .can_partially_complete(values_updated, editor, completer)
    }

    fn update_values(&mut self, editor: &mut Editor, completer: &mut dyn Completer) {
        self.track(editor);
        self.inner.update_values(editor, completer);
    }

    fn reset_position(&mut self) {
        self.inner.reset_position();
    }

    fn update_working_details(
        &mut self,
        editor: &mut Editor,
        completer: &mut dyn Completer,
        painter: &Painter,
    ) {
        self.track(editor);
        self.inner
            .update_working_details(editor, completer, painter);
    }

    fn replace_in_buffer(&self, editor: &mut Editor) {
        self.inner.replace_in_buffer(editor);
    }

    fn menu_required_lines(&self, terminal_columns: u16) -> u16 {
        if self.empty() {
            0
        } else {
            self.inner.menu_required_lines(terminal_columns)
        }
    }

    fn menu_string(&self, available_lines: u16, use_ansi_coloring: bool) -> String {
        if self.empty() {
            String::new()
        } else {
            self.inner.menu_string(available_lines, use_ansi_coloring)
        }
    }

    fn min_rows(&self) -> u16 {
        if self.empty() {
            0
        } else {
            self.inner.min_rows()
        }
    }

    fn get_values(&self) -> &[Suggestion] {
        self.inner.get_values()
    }

    fn results_are_provisional(&self) -> bool {
        self.inner.results_are_provisional()
    }

    fn is_awaiting_first_answer(&self) -> bool {
        self.inner.is_awaiting_first_answer()
    }

    fn set_cursor_pos(&mut self, pos: (u16, u16)) {
        self.inner.set_cursor_pos(pos);
    }

    fn selection_at(
        &self,
        column: u16,
        menu_row: u16,
        terminal_columns: u16,
        available_lines: u16,
    ) -> Option<usize> {
        self.inner
            .selection_at(column, menu_row, terminal_columns, available_lines)
    }

    fn set_selection(&mut self, index: usize) {
        self.inner.set_selection(index);
    }
}
