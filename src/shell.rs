//! The interactive shell: a full-screen ratatui app with the results of past
//! statements in a scrollable pane and the query editor below it.

mod ansi;
mod app;
mod buffer;
mod clipboard;
mod history;

pub use app::run;
