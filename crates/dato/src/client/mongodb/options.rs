//! MongoDB login parameters.

/// From `dato mongodb`, `\connect mongodb` or the wizard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MongoOptions {
    /// A `mongodb://` or `mongodb+srv://` connection string. When set, it
    /// replaces `host`, `port`, `user` and `auth_source`.
    pub uri: Option<String>,
    pub host: String,
    pub port: u16,
    /// Empty connects without authentication.
    pub user: String,
    pub password: Option<String>,
    /// `-p` was given: ask for the password before connecting.
    pub password_required: bool,
    /// Database the user is defined in; the driver's default when `None`.
    pub auth_source: Option<String>,
    /// Database in use at start; `test` when `None`.
    pub database: Option<String>,
}

impl Default for MongoOptions {
    fn default() -> Self {
        Self {
            uri: None,
            host: "localhost".into(),
            port: 27017,
            user: String::new(),
            password: None,
            password_required: false,
            auth_source: None,
            database: None,
        }
    }
}

impl MongoOptions {
    /// `host[:port]` of the server these options connect to: the first host of
    /// the connection string, when there is one.
    pub fn endpoint(&self) -> String {
        match &self.uri {
            Some(uri) => {
                let rest = uri.split_once("://").map_or(uri.as_str(), |(_, r)| r);
                let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
                let end = rest.find(['/', '?']).unwrap_or(rest.len());
                rest[..end].split(',').next().unwrap_or("").to_string()
            }
            None => format!("{}:{}", self.host, self.port),
        }
    }

    /// The user to connect as: the connection string's, else `user`.
    pub fn user_name(&self) -> String {
        match &self.uri {
            Some(uri) => {
                let rest = uri.split_once("://").map_or(uri.as_str(), |(_, r)| r);
                let authority = &rest[..rest.find(['/', '?']).unwrap_or(rest.len())];
                authority
                    .rsplit_once('@')
                    .map(|(cred, _)| cred.split(':').next().unwrap_or("").to_string())
                    .unwrap_or_default()
            }
            None => self.user.clone(),
        }
    }

    /// Moves a password written in the connection string to `password`, so
    /// that it is not stored with the string.
    pub fn take_uri_password(&mut self) {
        let Some(uri) = &self.uri else { return };
        let Some((scheme, rest)) = uri.split_once("://") else {
            return;
        };
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let Some((cred, host)) = rest[..end].rsplit_once('@') else {
            return;
        };
        let Some((user, password)) = cred.split_once(':') else {
            return;
        };
        let stripped = format!("{scheme}://{user}@{host}{}", &rest[end..]);
        self.password = Some(percent_decode(password));
        self.uri = Some(stripped);
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_uri(uri: &str) -> MongoOptions {
        MongoOptions {
            uri: Some(uri.into()),
            ..Default::default()
        }
    }

    #[test]
    fn endpoint_and_user_from_uri() {
        let o = with_uri("mongodb://ann:s3cret@db1:27018,db2/app?tls=true");
        assert_eq!(o.endpoint(), "db1:27018");
        assert_eq!(o.user_name(), "ann");
        assert_eq!(
            with_uri("mongodb+srv://c.example.net").endpoint(),
            "c.example.net"
        );
        assert_eq!(MongoOptions::default().endpoint(), "localhost:27017");
    }

    #[test]
    fn password_leaves_the_uri() {
        let mut o = with_uri("mongodb://ann:p%40ss@db1/app?x=1");
        o.take_uri_password();
        assert_eq!(o.uri.as_deref(), Some("mongodb://ann@db1/app?x=1"));
        assert_eq!(o.password.as_deref(), Some("p@ss"));
        let mut plain = with_uri("mongodb://db1");
        plain.take_uri_password();
        assert_eq!(plain.uri.as_deref(), Some("mongodb://db1"));
        assert_eq!(plain.password, None);
    }
}
