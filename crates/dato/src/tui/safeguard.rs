//! Safeguard prompts shown as modals on the terminal. Any terminal failure
//! counts as a refusal.

use crate::safeguard::Prompter;
use crate::ui::organisms::{ConfirmModal, NoticeModal, PasswordModal};
use crate::ui::term;

pub struct Modals;

/// The full-screen shell hands the terminal over; start from a clear screen.
/// The shell redraws everything once the modal is gone.
fn fresh_screen() {
    use crossterm::cursor::MoveTo;
    use crossterm::terminal::{Clear, ClearType};
    let _ = crossterm::execute!(std::io::stdout(), Clear(ClearType::All), MoveTo(0, 0));
}

impl Prompter for Modals {
    fn confirm(&mut self) -> bool {
        fresh_screen();
        let mut modal =
            ConfirmModal::new("This query will UPDATE or DELETE data. Do you want to send it?");
        matches!(term::run(&mut modal), Ok(Some(())))
    }

    fn password(&mut self) -> Option<String> {
        fresh_screen();
        term::run(&mut PasswordModal::default()).ok().flatten()
    }

    fn blocked(&mut self, message: &str) {
        fresh_screen();
        if term::run(&mut NoticeModal::new(message)).is_err() {
            eprintln!("{}", super::error_line(message, super::use_color()));
        }
    }
}
