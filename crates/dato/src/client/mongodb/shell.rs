//! Reads mongosh-style statements: `show dbs`, `use app`,
//! `db.users.find({age: {$gt: 30}}).sort({age: -1}).limit(5)`.
//!
//! Arguments are relaxed JSON as the shell accepts it: unquoted keys, single
//! quotes, trailing commas, `/regex/i`, and the usual constructors
//! (`ObjectId("..")`, `ISODate("..")`, `NumberLong(1)`, ...). Extended JSON
//! (`{"$oid": ".."}`) works too.

use ::mongodb::bson::{
    Binary, Bson, DateTime, Decimal128, Document, Regex, oid::ObjectId, spec::BinarySubtype,
};

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    ShowDatabases,
    ShowCollections,
    Use(String),
    Call(Call),
}

/// `db.<collection>.<method>(args)` followed by chained calls, or `db.<method>(args)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// `None` for calls on `db` itself.
    pub collection: Option<String>,
    pub method: String,
    pub args: Vec<Bson>,
    /// `.sort(..)`, `.limit(..)`: calls after the first.
    pub chain: Vec<(String, Vec<Bson>)>,
}

pub fn parse(stmt: &str) -> Result<Statement, String> {
    let stmt = stmt.trim().trim_end_matches(';').trim();
    let words: Vec<&str> = stmt.split_whitespace().collect();
    match words.as_slice() {
        [show, what] if show.eq_ignore_ascii_case("show") => {
            return match what.to_ascii_lowercase().as_str() {
                "dbs" | "databases" => Ok(Statement::ShowDatabases),
                "collections" | "tables" => Ok(Statement::ShowCollections),
                _ => Err(format!("unknown show target: {what}")),
            };
        }
        [use_, db] if use_.eq_ignore_ascii_case("use") => {
            let db = db.trim_matches(|c| c == '"' || c == '\'' || c == '`');
            return Ok(Statement::Use(db.to_string()));
        }
        _ => {}
    }
    let mut p = Parser::new(stmt);
    let call = p.call()?;
    p.ws();
    if !p.eof() {
        return Err(p.error("unexpected text after the statement"));
    }
    Ok(Statement::Call(call))
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
}

type Res<T> = Result<T, String>;

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, i: 0 }
    }

    fn eof(&self) -> bool {
        self.i >= self.s.len()
    }

    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn error(&self, msg: &str) -> String {
        let near: String = self.rest().chars().take(20).collect();
        if near.is_empty() {
            format!("{msg} at the end of the statement")
        } else {
            format!("{msg} near `{near}`")
        }
    }

    fn expect(&mut self, c: char) -> Res<()> {
        self.ws();
        if self.eat(c) {
            Ok(())
        } else {
            Err(self.error(&format!("expected `{c}`")))
        }
    }

    /// Skips whitespace and `//` and `/* */` comments.
    fn ws(&mut self) {
        loop {
            let t = self.rest().trim_start();
            self.i = self.s.len() - t.len();
            if t.starts_with("//") {
                self.i += t.find('\n').unwrap_or(t.len());
            } else if t.starts_with("/*") {
                self.i += t.find("*/").map_or(t.len(), |e| e + 2);
            } else {
                return;
            }
        }
    }

    fn ident(&mut self) -> Option<&'a str> {
        let start = self.i;
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' || c == '$' {
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
        (self.i > start).then(|| &self.s[start..self.i])
    }

    fn call(&mut self) -> Res<Call> {
        self.ws();
        if self.ident() != Some("db") {
            return Err("expected `db.<collection>.<method>(...)`, `show dbs`, \
                        `show collections` or `use <database>`"
                .into());
        }
        let mut path: Vec<String> = Vec::new();
        let mut collection = None;
        let (method, args) = loop {
            self.ws();
            if !self.eat('.') {
                return Err(self.error("expected `.`"));
            }
            self.ws();
            let name = self.ident().ok_or_else(|| self.error("expected a name"))?;
            self.ws();
            if self.peek() != Some('(') {
                path.push(name.to_string());
                continue;
            }
            let args = self.args()?;
            if name == "getCollection" && path.is_empty() && collection.is_none() {
                match args.as_slice() {
                    [Bson::String(c)] => collection = Some(c.clone()),
                    _ => return Err("getCollection takes a collection name".into()),
                }
                continue;
            }
            break (name.to_string(), args);
        };
        let collection = match (collection, path.is_empty()) {
            (Some(_), false) => return Err("unexpected name after getCollection(..)".into()),
            (Some(c), true) => Some(c),
            (None, true) => None,
            (None, false) => Some(path.join(".")),
        };
        let mut chain = Vec::new();
        loop {
            self.ws();
            if !self.eat('.') {
                break;
            }
            self.ws();
            let name = self.ident().ok_or_else(|| self.error("expected a name"))?;
            self.ws();
            chain.push((name.to_string(), self.args()?));
        }
        Ok(Call {
            collection,
            method,
            args,
            chain,
        })
    }

    fn args(&mut self) -> Res<Vec<Bson>> {
        self.expect('(')?;
        let mut out = Vec::new();
        loop {
            self.ws();
            if self.eat(')') {
                return Ok(out);
            }
            out.push(self.value()?);
            self.ws();
            if !self.eat(',') {
                self.expect(')')?;
                return Ok(out);
            }
        }
    }

    fn value(&mut self) -> Res<Bson> {
        self.ws();
        match self.peek() {
            None => Err(self.error("expected a value")),
            Some('{') => self.document().map(extended),
            Some('[') => self.array(),
            Some(q @ ('"' | '\'')) => self.string(q).map(Bson::String),
            Some('/') => self.regex(),
            Some(c) if c == '-' || c == '+' || c == '.' || c.is_ascii_digit() => self.number(),
            Some(c) if c.is_alphabetic() || c == '_' || c == '$' => self.word(),
            Some(_) => Err(self.error("unexpected character")),
        }
    }

    fn document(&mut self) -> Res<Document> {
        self.expect('{')?;
        let mut doc = Document::new();
        loop {
            self.ws();
            if self.eat('}') {
                return Ok(doc);
            }
            let key = match self.peek() {
                Some(q @ ('"' | '\'')) => self.string(q)?,
                _ => self
                    .ident()
                    .ok_or_else(|| self.error("expected a field name"))?
                    .to_string(),
            };
            self.expect(':')?;
            let v = self.value()?;
            doc.insert(key, v);
            self.ws();
            if !self.eat(',') {
                self.expect('}')?;
                return Ok(doc);
            }
        }
    }

    fn array(&mut self) -> Res<Bson> {
        self.expect('[')?;
        let mut out = Vec::new();
        loop {
            self.ws();
            if self.eat(']') {
                return Ok(Bson::Array(out));
            }
            out.push(self.value()?);
            self.ws();
            if !self.eat(',') {
                self.expect(']')?;
                return Ok(Bson::Array(out));
            }
        }
    }

    fn string(&mut self, quote: char) -> Res<String> {
        self.bump();
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("unterminated string".into()),
                Some(c) if c == quote => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('b') => out.push('\u{8}'),
                    Some('f') => out.push('\u{c}'),
                    Some('0') => out.push('\0'),
                    Some('u') => {
                        let hex: String = self.rest().chars().take(4).collect();
                        let code = u32::from_str_radix(&hex, 16)
                            .ok()
                            .filter(|_| hex.len() == 4)
                            .ok_or_else(|| self.error("bad \\u escape"))?;
                        self.i += 4;
                        out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                    }
                    Some(c) => out.push(c),
                    None => return Err("unterminated string".into()),
                },
                Some(c) => out.push(c),
            }
        }
    }

    fn regex(&mut self) -> Res<Bson> {
        self.bump();
        let mut pattern = String::new();
        loop {
            match self.bump() {
                None => return Err("unterminated regular expression".into()),
                Some('/') => break,
                Some('\\') => {
                    pattern.push('\\');
                    pattern.extend(self.bump());
                }
                Some(c) => pattern.push(c),
            }
        }
        let mut options = String::new();
        while let Some(c @ ('i' | 'm' | 's' | 'x' | 'u')) = self.peek() {
            options.push(c);
            self.bump();
        }
        Ok(Bson::RegularExpression(Regex { pattern, options }))
    }

    fn number(&mut self) -> Res<Bson> {
        let start = self.i;
        self.eat('-');
        self.eat('+');
        while let Some(c) = self.peek() {
            let exp_sign = matches!(c, '+' | '-')
                && matches!(self.s[..self.i].chars().last(), Some('e' | 'E'));
            if c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E') || exp_sign {
                self.bump();
            } else {
                break;
            }
        }
        let text = self.s[start..self.i].trim_start_matches('+');
        if text.is_empty() || text == "-" {
            return Err(self.error("expected a number"));
        }
        if let Ok(n) = text.parse::<i32>() {
            return Ok(Bson::Int32(n));
        }
        if let Ok(n) = text.parse::<i64>() {
            return Ok(Bson::Int64(n));
        }
        text.parse::<f64>()
            .map(Bson::Double)
            .map_err(|_| format!("not a number: {text}"))
    }

    /// Literals and constructors: `true`, `null`, `ObjectId("..")`, `new Date()`.
    fn word(&mut self) -> Res<Bson> {
        let mut name = self.ident().unwrap_or_default();
        self.ws();
        if name == "new" {
            name = self.ident().ok_or_else(|| self.error("expected a name"))?;
            self.ws();
        }
        match name {
            "true" => return Ok(Bson::Boolean(true)),
            "false" => return Ok(Bson::Boolean(false)),
            "null" | "undefined" => return Ok(Bson::Null),
            "NaN" => return Ok(Bson::Double(f64::NAN)),
            "Infinity" => return Ok(Bson::Double(f64::INFINITY)),
            "MinKey" if self.peek() != Some('(') => return Ok(Bson::MinKey),
            "MaxKey" if self.peek() != Some('(') => return Ok(Bson::MaxKey),
            _ => {}
        }
        if self.peek() != Some('(') {
            return Err(format!("unknown name `{name}`"));
        }
        let args = self.args()?;
        construct(name, &args)
    }
}

/// Turns a single-key Extended JSON document (`{"$oid": ".."}`) into its value.
fn extended(doc: Document) -> Bson {
    let single_dollar = doc.len() == 1 && doc.keys().all(|k| k.starts_with('$'));
    let multi = doc.contains_key("$date")
        || doc.contains_key("$timestamp")
        || doc.contains_key("$regularExpression")
        || doc.contains_key("$binary");
    if single_dollar || multi {
        let kinds = [
            "$oid",
            "$date",
            "$numberLong",
            "$numberInt",
            "$numberDouble",
            "$numberDecimal",
            "$uuid",
            "$regularExpression",
            "$timestamp",
            "$binary",
            "$minKey",
            "$maxKey",
        ];
        if doc.keys().any(|k| kinds.contains(&k.as_str())) {
            let json = Bson::Document(doc.clone()).into_relaxed_extjson();
            if let Ok(b) = Bson::try_from(json) {
                return b;
            }
        }
    }
    Bson::Document(doc)
}

fn text(name: &str, args: &[Bson]) -> Res<String> {
    match args {
        [Bson::String(s)] => Ok(s.clone()),
        _ => Err(format!("{name} takes one string")),
    }
}

fn construct(name: &str, args: &[Bson]) -> Res<Bson> {
    match name {
        "ObjectId" => match args {
            [] => Ok(Bson::ObjectId(ObjectId::new())),
            _ => {
                let t = text(name, args)?;
                ObjectId::parse_str(&t)
                    .map(Bson::ObjectId)
                    .map_err(|_| format!("not an ObjectId: {t}"))
            }
        },
        "ISODate" | "Date" => match args {
            [] => Ok(Bson::DateTime(DateTime::now())),
            [Bson::String(s)] => DateTime::parse_rfc3339_str(s)
                .or_else(|_| DateTime::parse_rfc3339_str(format!("{s}T00:00:00Z")))
                .map(Bson::DateTime)
                .map_err(|_| format!("not a date: {s}")),
            [Bson::Int32(n)] => Ok(Bson::DateTime(DateTime::from_millis(i64::from(*n)))),
            [Bson::Int64(n)] => Ok(Bson::DateTime(DateTime::from_millis(*n))),
            _ => Err(format!("{name} takes an ISO 8601 string or milliseconds")),
        },
        "NumberInt" | "Int32" => number(name, args).and_then(|n| {
            i32::try_from(n)
                .map(Bson::Int32)
                .map_err(|_| format!("{name} out of range"))
        }),
        "NumberLong" | "Long" | "Int64" => number(name, args).map(Bson::Int64),
        "Double" | "NumberDouble" => match args {
            [Bson::Int32(n)] => Ok(Bson::Double(f64::from(*n))),
            [Bson::Int64(n)] => Ok(Bson::Double(*n as f64)),
            [Bson::Double(n)] => Ok(Bson::Double(*n)),
            [Bson::String(s)] => s
                .parse()
                .map(Bson::Double)
                .map_err(|_| format!("not a number: {s}")),
            _ => Err(format!("{name} takes a number")),
        },
        "NumberDecimal" | "Decimal128" => {
            let t = match args {
                [Bson::Int32(n)] => n.to_string(),
                [Bson::Int64(n)] => n.to_string(),
                [Bson::Double(n)] => n.to_string(),
                _ => text(name, args)?,
            };
            t.parse::<Decimal128>()
                .map(Bson::Decimal128)
                .map_err(|_| format!("not a decimal: {t}"))
        }
        "UUID" => {
            let t = text(name, args)?;
            ::mongodb::bson::Uuid::parse_str(&t)
                .map(|u| {
                    Bson::Binary(Binary {
                        subtype: BinarySubtype::Uuid,
                        bytes: u.bytes().to_vec(),
                    })
                })
                .map_err(|_| format!("not a UUID: {t}"))
        }
        "RegExp" => match args {
            [Bson::String(p)] => Ok(Bson::RegularExpression(Regex {
                pattern: p.clone(),
                options: String::new(),
            })),
            [Bson::String(p), Bson::String(o)] => Ok(Bson::RegularExpression(Regex {
                pattern: p.clone(),
                options: o.clone(),
            })),
            _ => Err("RegExp takes a pattern and optional flags".into()),
        },
        "MinKey" => Ok(Bson::MinKey),
        "MaxKey" => Ok(Bson::MaxKey),
        _ => Err(format!("unknown function `{name}`")),
    }
}

fn number(name: &str, args: &[Bson]) -> Res<i64> {
    match args {
        [Bson::Int32(n)] => Ok(i64::from(*n)),
        [Bson::Int64(n)] => Ok(*n),
        [Bson::Double(n)] if n.fract() == 0.0 => Ok(*n as i64),
        [Bson::String(s)] => s.trim().parse().map_err(|_| format!("not an integer: {s}")),
        _ => Err(format!("{name} takes an integer")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::mongodb::bson::{bson, doc};

    fn call(s: &str) -> Call {
        match parse(s).unwrap() {
            Statement::Call(c) => c,
            other => panic!("not a call: {other:?}"),
        }
    }

    #[test]
    fn shell_commands() {
        assert_eq!(parse("show dbs").unwrap(), Statement::ShowDatabases);
        assert_eq!(
            parse("SHOW COLLECTIONS;").unwrap(),
            Statement::ShowCollections
        );
        assert_eq!(parse("use app").unwrap(), Statement::Use("app".into()));
        assert!(parse("show nothing").is_err());
    }

    #[test]
    fn find_with_chain() {
        let c = call(
            "db.users.find({age: {$gt: 30}, name: 'Ann'}, {name: 1}).sort({age: -1}).limit(5);",
        );
        assert_eq!(c.collection.as_deref(), Some("users"));
        assert_eq!(c.method, "find");
        assert_eq!(
            c.args,
            [
                bson!({"age": {"$gt": 30}, "name": "Ann"}),
                bson!({"name": 1})
            ]
        );
        assert_eq!(c.chain.len(), 2);
        assert_eq!(c.chain[1], ("limit".into(), vec![Bson::Int32(5)]));
    }

    #[test]
    fn dotted_and_quoted_collections() {
        assert_eq!(call("db.a.b.find()").collection.as_deref(), Some("a.b"));
        let c = call(r#"db.getCollection("my-coll").countDocuments({})"#);
        assert_eq!(c.collection.as_deref(), Some("my-coll"));
        assert_eq!(c.method, "countDocuments");
        assert_eq!(call("db.runCommand({ping: 1})").collection, None);
    }

    #[test]
    fn relaxed_values() {
        let c = call(
            r#"db.t.insertOne({a: [1, 2.5, -3,], "b": 'it\'s', c: null, d: true, e: /^x/i, n: NumberLong("9007199254740993")})"#,
        );
        let Bson::Document(d) = &c.args[0] else {
            panic!()
        };
        assert_eq!(d.get("a"), Some(&bson!([1, 2.5, -3])));
        assert_eq!(d.get_str("b").unwrap(), "it's");
        assert_eq!(d.get("c"), Some(&Bson::Null));
        assert_eq!(
            d.get("e"),
            Some(&Bson::RegularExpression(Regex {
                pattern: "^x".into(),
                options: "i".into()
            }))
        );
        assert_eq!(d.get("n"), Some(&Bson::Int64(9007199254740993)));
    }

    #[test]
    fn constructors() {
        let c = call(
            r#"db.t.find({_id: ObjectId("507f1f77bcf86cd799439011"), at: ISODate("2024-01-02T03:04:05Z")})"#,
        );
        let Bson::Document(d) = &c.args[0] else {
            panic!()
        };
        assert!(matches!(d.get("_id"), Some(Bson::ObjectId(_))));
        assert!(matches!(d.get("at"), Some(Bson::DateTime(_))));
        assert!(parse("db.t.find({_id: ObjectId('zz')})").is_err());
    }

    #[test]
    fn extended_json_documents() {
        let c = call(r#"db.t.find({_id: {"$oid": "507f1f77bcf86cd799439011"}})"#);
        assert_eq!(
            c.args[0],
            Bson::Document(
                doc! { "_id": ObjectId::parse_str("507f1f77bcf86cd799439011").unwrap() }
            )
        );
        let c = call(r#"db.t.find({a: {"$gt": 1}})"#);
        assert_eq!(c.args[0], bson!({"a": {"$gt": 1}}));
    }

    #[test]
    fn errors_point_at_the_problem() {
        assert!(parse("select 1").unwrap_err().contains("db.<collection>"));
        assert!(parse("db.t.find({a: })").is_err());
        assert!(
            parse("db.t.find({a: 1}) extra")
                .unwrap_err()
                .contains("unexpected")
        );
        assert!(
            parse("db.t.find({a: 'x)")
                .unwrap_err()
                .contains("unterminated")
        );
    }
}
