//! `dato file PATH...`.

use clap::Parser;

use crate::client::ConnectOptions;
use crate::server::Server;

use super::ServerCmd;

#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "file",
    about = "Query static JSON, BSON, XML, CSV and Parquet files with SQL"
)]
pub struct File {
    /// Files to open, or directories whose JSON, BSON, XML, CSV and Parquet files are all
    /// opened. Each file is a table named after its file name.
    #[arg(value_name = "PATH", required = true)]
    pub paths: Vec<String>,
}

impl ServerCmd for File {
    const SERVER: Server = Server::File;

    fn options(&self) -> ConnectOptions {
        ConnectOptions::file(self.paths.iter().map(String::as_str))
    }
}
