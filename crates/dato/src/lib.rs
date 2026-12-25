//! `dato`: a database CLI with completion, syntax highlighting and table formats.
//!
//! The crate is split into backend-agnostic building blocks (`editor`, `render`,
//! `special`, `tui`) and per-server clients under `client`.

pub mod auth;
pub mod cli;
pub mod client;
pub mod connect;
pub mod dialect;
pub mod editor;
pub mod export;
pub mod import;
pub mod paging;
pub mod paths;
pub mod refresh;
pub mod render;
pub mod safeguard;
pub mod server;
pub mod settings;
pub mod special;
pub mod sql;
pub mod store;
pub mod tui;
pub mod ui;
pub mod update;
