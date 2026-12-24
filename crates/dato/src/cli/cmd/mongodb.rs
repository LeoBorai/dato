//! `dato mongodb [-h HOST] [-P PORT] [-u USER] [-p] [--auth-source DB] [URI | DB]`.
//!
//! The target is a `mongodb://` or `mongodb+srv://` connection string, or the
//! name of the database to start in.

use clap::{ArgAction, Parser};

use crate::client::{ConnectOptions, MongoOptions};
use crate::server::Server;

use super::ServerCmd;

#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "mongodb",
    about = "Connect to a MongoDB server",
    disable_help_flag = true
)]
pub struct MongoDb {
    /// Server host.
    #[arg(short = 'h', long, default_value = "localhost")]
    pub host: String,

    /// TCP port.
    #[arg(short = 'P', long, default_value_t = 27017)]
    pub port: u16,

    /// User name. Without one the connection is not authenticated.
    #[arg(short = 'u', long)]
    pub user: Option<String>,

    /// Ask for the password (input is not echoed).
    #[arg(short = 'p', long)]
    pub password: bool,

    /// Database the user is defined in.
    #[arg(long)]
    pub auth_source: Option<String>,

    /// A `mongodb://` or `mongodb+srv://` connection string, or the name of
    /// the database to start in.
    pub target: Option<String>,

    /// Print help.
    #[arg(long, action = ArgAction::Help)]
    help: Option<bool>,
}

impl ServerCmd for MongoDb {
    const SERVER: Server = Server::MongoDb;

    fn options(&self) -> ConnectOptions {
        let (uri, database) = match self.target.as_deref() {
            Some(t) if t.contains("://") => (Some(t.to_string()), None),
            Some(t) => (None, Some(t.to_string())),
            None => (None, None),
        };
        ConnectOptions::MongoDb(MongoOptions {
            uri,
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone().unwrap_or_default(),
            password: None,
            password_required: self.password,
            auth_source: self.auth_source.clone(),
            database,
        })
    }
}
