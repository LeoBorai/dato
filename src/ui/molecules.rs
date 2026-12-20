//! Molecules: atoms combined into something that does one job.
//!
//! The inline flows' labeled field (an input with its label and error line),
//! and, for the full-screen shell, finding text, the suggestion list, SQL with
//! visible whitespace, and the text editor.

pub mod find_text;
mod labeled_field;
pub mod sql_highlight;
pub mod suggestion_menu;
pub mod table_lines;
pub mod text_editor;

pub use find_text::{FindText, wrap_lines};
pub use labeled_field::{Choice, FieldInput, LabeledField};
pub use sql_highlight::{sql_highlight, sql_spans};
pub use suggestion_menu::SuggestionMenu;
pub use table_lines::TableLines;
pub use text_editor::{Edit, Scope, TextEditor};
