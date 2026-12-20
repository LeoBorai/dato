//! Atoms: the smallest pieces.
//!
//! Line-based widgets for the inline flows (select list, text and password
//! input), and the building blocks the full-screen shell draws with: ANSI
//! parsing, the text buffer, the input history, the clipboard, token styles and
//! the panel block.

pub mod ansi;
pub mod browser;
pub mod clipboard;
pub mod input_history;
pub mod json_style;
pub mod line_style;
mod panel_block;
mod password_input;
pub(crate) mod path_input;
mod select_list;
pub mod text_buffer;
mod text_input;
mod viewport;

pub use input_history::InputHistory;
pub use panel_block::{Panel, panel_block};
pub use password_input::PasswordInput;
pub use path_input::PathInput;
pub use select_list::SelectList;
pub use text_buffer::TextBuffer;
pub use text_input::TextInput;
pub use viewport::{Viewport, clip, visible_width};
