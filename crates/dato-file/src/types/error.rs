use thiserror::Error;

use crate::types::span::Span;

#[derive(Debug, Error)]
pub enum FileError {
    #[error("parse error at {span:?}: {message}")]
    Parse { message: String, span: Span },

    #[error("type error: {0}")]
    Type(String),

    #[error("plan error: {0}")]
    Plan(String),

    #[error("execution error: {0}")]
    Exec(String),

    #[error("source error: {0}")]
    Source(String),

    #[error("{0}")]
    NotFound(String),

    /// A file or directory could not be opened.
    #[error("{0}")]
    Open(String),

    /// The query was cancelled by the user.
    #[error("interrupted")]
    Interrupted,

    #[error(transparent)]
    Io(#[from] std::io::Error),
}
