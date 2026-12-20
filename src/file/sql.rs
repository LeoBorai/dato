//! Lexer, AST and parser for the file engine's SQL dialect. No I/O, no evaluation —
//! this crate never learns what a file is.

pub mod ast;
pub mod lexer;
pub mod parser;
pub mod token;

use crate::file::types::FileError;

pub use ast::*;
pub use parser::parse;
pub use token::{KEYWORDS, Token, TokenKind};

/// Lexes `src` without parsing it — used by the editor to detect statement
/// boundaries (a `;` outside a string or comment) ahead of a full parse.
pub fn tokenize(src: &str) -> Result<Vec<Token>, FileError> {
    lexer::tokenize(src)
}
