//! Organisms: complete pieces built from molecules.
//!
//! The inline flows (the connect wizard, the welcome screen, the modals) and
//! the panels of the full-screen shell with their dialogs.

mod cell_modal;
mod connect_wizard;
mod console_panel;
mod copy_menu;
mod editor_panel;
mod filter_modal;
mod modal;
mod quit_dialog;
mod results_panel;
mod status_bar;
mod table_wrap;
mod welcome;

pub use cell_modal::{CellKey, CellModal};
pub use connect_wizard::{ConnectWizard, NewConnection};
pub use console_panel::{ConsoleKey, ConsolePanel};
pub use copy_menu::{CopyFormat, CopyKey, CopyMenu};
pub use editor_panel::EditorPanel;
pub use filter_modal::{FilterKey, FilterModal};
pub use modal::{ConfirmModal, NoticeModal, PasswordModal};
pub use quit_dialog::draw_quit_dialog;
pub use results_panel::{Entry, ResultsKey, ResultsPanel};
pub use status_bar::{REPO_URL, StatusBar};
pub use table_wrap::{is_boxed_table, wrap_table};
pub use welcome::{Welcome, WelcomeChoice, WelcomeItem};
