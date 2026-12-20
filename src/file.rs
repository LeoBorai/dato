//! Static file query engine: SQL over JSON, BSON, CSV and Parquet files.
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
//! [`FileEngine`] ties them together; `client::file` exposes it as a client.

pub mod catalog;
pub mod exec;
pub mod plan;
pub mod source;
pub mod sql;
pub mod types;
