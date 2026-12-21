//! Static file query engine: SQL over JSON, BSON, XML, CSV and Parquet files.
//!
//! The engine is self-contained and does no terminal I/O:
//!
//! - [`types`]: values, schemas, batches and errors.
//! - [`sql`]: lexer, AST and parser.
//! - [`catalog`]: table providers, the extension registry and named tables.
//! - [`plan`]: binder, logical plans and optimizer.
//! - [`exec`]: physical operators.
//! - [`source`]: file format adapters.
//!
//! [`Engine`] ties them together: it opens files and runs SQL over them.

pub mod catalog;
pub mod engine;
pub mod exec;
pub mod plan;
pub mod source;
pub mod sql;
pub mod types;

pub use engine::{
    EXTENSIONS, Engine, Interrupter, Outcome, Source, formats, is_supported, type_name,
};
