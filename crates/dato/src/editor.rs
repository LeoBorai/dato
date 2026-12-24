//! Query editing helpers: SQL completion, highlighting and the external editor.

mod completer;
mod context;
pub mod external;
mod highlighter;
mod mongo;

pub use completer::{Candidate, Kind, candidates};
pub use highlighter::{spans, spans_with};
