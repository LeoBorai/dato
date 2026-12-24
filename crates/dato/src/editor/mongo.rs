//! Completion for MongoDB shell statements: `show`/`use`, collections and
//! methods after `db.`, fields and `$` operators inside call arguments.
//!
//! A scan of the statement before the cursor, not a parser: it must cope with
//! the unfinished statements that are normal while typing.

use super::completer::{Candidate, Kind, rank};
use super::context::fragment_start;
use crate::tui::session::{Relation, SchemaCache};

const STATEMENTS: &[&str] = &["db", "show", "use"];
const SHOW: &[&str] = &["collections", "databases", "dbs"];

const DB_METHODS: &[&str] = &[
    "createCollection",
    "dropDatabase",
    "getCollection",
    "getCollectionNames",
    "getName",
    "runCommand",
    "stats",
];

const COLLECTION_METHODS: &[&str] = &[
    "aggregate",
    "countDocuments",
    "deleteMany",
    "deleteOne",
    "distinct",
    "drop",
    "estimatedDocumentCount",
    "find",
    "findOne",
    "getIndexes",
    "insertMany",
    "insertOne",
    "replaceOne",
    "updateMany",
    "updateOne",
];

const CURSOR_METHODS: &[&str] = &["limit", "projection", "skip", "sort"];

const QUERY_OPERATORS: &[&str] = &[
    "$all",
    "$and",
    "$elemMatch",
    "$eq",
    "$exists",
    "$expr",
    "$gt",
    "$gte",
    "$in",
    "$lt",
    "$lte",
    "$mod",
    "$ne",
    "$nin",
    "$nor",
    "$not",
    "$or",
    "$regex",
    "$size",
    "$text",
    "$type",
];

const UPDATE_OPERATORS: &[&str] = &[
    "$addToSet",
    "$currentDate",
    "$inc",
    "$max",
    "$min",
    "$mul",
    "$pop",
    "$pull",
    "$push",
    "$rename",
    "$set",
    "$setOnInsert",
    "$unset",
];

const PIPELINE_OPERATORS: &[&str] = &[
    "$add",
    "$addFields",
    "$avg",
    "$bucket",
    "$concat",
    "$cond",
    "$count",
    "$dateToString",
    "$divide",
    "$facet",
    "$first",
    "$group",
    "$ifNull",
    "$last",
    "$limit",
    "$lookup",
    "$match",
    "$max",
    "$merge",
    "$min",
    "$multiply",
    "$out",
    "$project",
    "$push",
    "$replaceRoot",
    "$sample",
    "$set",
    "$skip",
    "$sort",
    "$subtract",
    "$sum",
    "$toString",
    "$unionWith",
    "$unwind",
];

const FUNCTIONS: &[&str] = &[
    "ISODate",
    "NumberDecimal",
    "NumberInt",
    "NumberLong",
    "ObjectId",
    "RegExp",
    "UUID",
    "false",
    "null",
    "true",
];

/// Where the cursor is in the statement.
#[derive(Debug, PartialEq, Eq)]
enum Place<'a> {
    /// Start of a statement.
    Statement,
    Show,
    Use,
    /// After `db.`.
    Db,
    /// After `db.<collection>.`.
    Collection,
    /// After `db.<collection>.<method>(...).`.
    Chain {
        method: &'a str,
    },
    /// Where a field name goes in an argument.
    Key {
        collection: Option<&'a str>,
        method: &'a str,
    },
    /// Where a value goes in an argument.
    Value {
        collection: Option<&'a str>,
        method: &'a str,
    },
    Nothing,
}

/// `(collection, method)` of the call text before an opening parenthesis:
/// `db.users.find` or `db.getCollection("a-b").find`.
fn target(call: &str) -> Option<(Option<&str>, &str)> {
    let rest = call.trim().strip_prefix("db")?.strip_prefix('.')?;
    if let Some(rest) = rest.strip_prefix("getCollection(") {
        let (name, method) = rest.split_once(").")?;
        let name = name.trim().trim_matches(['"', '\'']);
        return Some((Some(name), method.trim()));
    }
    match rest.rsplit_once('.') {
        Some((collection, method)) => Some((Some(collection.trim()), method.trim())),
        None => Some((None, rest.trim())),
    }
}

/// Where `head`, the statement text before the typed fragment, leaves the cursor.
fn place(head: &str) -> Place<'_> {
    // Unmatched openers, with where they are; strings are skipped.
    let mut stack: Vec<(char, usize)> = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in head.char_indices() {
        if let Some(q) = quote {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, c) if c == q => quote = None,
                _ => {}
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => stack.push((c, i)),
            ')' | ']' | '}' => {
                stack.pop();
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Place::Nothing;
    }
    if let Some(&(_, open)) = stack.iter().find(|(c, _)| *c == '(') {
        let Some((collection, method)) = target(&head[..open]) else {
            return Place::Nothing;
        };
        let last = head.trim_end().chars().next_back();
        return match (stack.last().map(|(c, _)| *c), last) {
            (Some('{'), Some('{' | ',')) => Place::Key { collection, method },
            (Some('{'), Some(':')) | (Some('['), _) => Place::Value { collection, method },
            // The fragment starts the first or a later argument: `find(` `{` comes next.
            _ => Place::Nothing,
        };
    }
    let trimmed = head.trim();
    if trimmed.is_empty() {
        return Place::Statement;
    }
    if trimmed.eq_ignore_ascii_case("show") {
        return Place::Show;
    }
    if trimmed.eq_ignore_ascii_case("use") {
        return Place::Use;
    }
    let Some(base) = head.trim_end().strip_suffix('.') else {
        return Place::Nothing;
    };
    let base = base.trim();
    if base == "db" {
        return Place::Db;
    }
    if base.ends_with(')') {
        // `db.users.find({}).` or `db.getCollection("x").`
        return match base.find('(') {
            Some(open) if base[..open].ends_with("getCollection") => Place::Collection,
            Some(open) => match target(&base[..open]) {
                Some((_, method)) => Place::Chain { method },
                None => Place::Nothing,
            },
            None => Place::Nothing,
        };
    }
    match base.strip_prefix("db.") {
        Some(name) if !name.is_empty() && !name.contains(['(', ')', ' ']) => Place::Collection,
        _ => Place::Nothing,
    }
}

fn names<'a>(
    items: &'a [&'a str],
    kind: Kind,
    detail: &'a str,
) -> impl Iterator<Item = (&'a str, Kind, String)> {
    items.iter().map(move |n| (*n, kind, detail.to_string()))
}

fn operators(method: &str) -> Vec<&'static str> {
    let mut out: Vec<&str> = QUERY_OPERATORS.to_vec();
    match method {
        "aggregate" => out.extend(PIPELINE_OPERATORS),
        "updateOne" | "updateMany" | "replaceOne" => out.extend(UPDATE_OPERATORS),
        _ => {}
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn relation<'a>(cache: &'a SchemaCache, name: Option<&str>) -> Option<&'a Relation> {
    let name = name?;
    cache
        .relations
        .iter()
        .find(|r| r.name == name)
        .or_else(|| cache.find(name))
}

/// Candidates for the fragment before `pos`, with the fragment's start offset.
pub fn candidates(cache: &SchemaCache, line: &str, pos: usize) -> (usize, Vec<Candidate>) {
    let start = fragment_start(line, pos);
    let prefix_text = &line[start..pos];
    let prefix: Vec<char> = prefix_text
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect();
    // The statement under the cursor: after the last `;` outside a string.
    let mut stmt_start = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line[..start].char_indices() {
        match (quote, c) {
            (Some(_), _) if escaped => escaped = false,
            (Some(_), '\\') => escaped = true,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, ';') => stmt_start = i + 1,
            _ => {}
        }
    }
    let head = &line[stmt_start..start];
    let out = match place(head) {
        Place::Statement => rank(&prefix, names(STATEMENTS, Kind::Keyword, "keyword")),
        Place::Show => rank(&prefix, names(SHOW, Kind::Keyword, "keyword")),
        Place::Use => rank(
            &prefix,
            cache
                .databases
                .iter()
                .map(|d| (d.as_str(), Kind::Database, "database".to_string())),
        ),
        Place::Db => {
            let collections = cache.relations.iter().map(|r| {
                let label = match r.kind {
                    crate::client::RelationKind::Table => "collection",
                    crate::client::RelationKind::View => "view",
                };
                (r.name.as_str(), Kind::Table, label.to_string())
            });
            let mut hits = rank(
                &prefix,
                collections.chain(names(DB_METHODS, Kind::Method, "method")),
            );
            // Collections lead, whatever their rank.
            hits.sort_by_key(|c| c.kind != Kind::Table);
            hits
        }
        Place::Collection => rank(&prefix, names(COLLECTION_METHODS, Kind::Method, "method")),
        Place::Chain {
            method: "find" | "findOne",
        } => rank(
            &prefix,
            names(CURSOR_METHODS, Kind::Method, "cursor method"),
        ),
        Place::Chain { .. } | Place::Nothing => Vec::new(),
        Place::Key { collection, method } | Place::Value { collection, method }
            if prefix_text.starts_with('$') =>
        {
            let _ = collection;
            let ops = operators(method);
            rank(
                &prefix,
                ops.iter()
                    .map(|o| (*o, Kind::Operator, "operator".to_string())),
            )
        }
        Place::Key { collection, .. } => {
            let rel = relation(cache, collection);
            rank(
                &prefix,
                rel.into_iter().flat_map(|r| {
                    r.columns.iter().map(move |c| {
                        let detail = if c.type_name.is_empty() {
                            format!("field ({})", r.name)
                        } else {
                            format!("field {} ({})", c.type_name, r.name)
                        };
                        (c.name.as_str(), Kind::Column, detail)
                    })
                }),
            )
        }
        Place::Value { .. } if prefix.is_empty() => Vec::new(),
        Place::Value { .. } => rank(&prefix, names(FUNCTIONS, Kind::Function, "function")),
    };
    let mut out = out;
    out.truncate(100);
    (start, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ColumnInfo, RelationKind};
    use crate::server::Server;

    fn cache() -> SchemaCache {
        let col = |name: &str, ty: &str| ColumnInfo {
            name: name.into(),
            type_name: ty.into(),
            not_null: false,
            default: None,
            primary_key: name == "_id",
        };
        SchemaCache {
            server: Some(Server::MongoDb),
            relations: vec![
                Relation {
                    schema: None,
                    name: "orders".into(),
                    kind: RelationKind::Table,
                    columns: vec![
                        col("_id", "objectId"),
                        col("status", "string"),
                        col("total", "double"),
                    ],
                },
                Relation {
                    schema: None,
                    name: "users".into(),
                    kind: RelationKind::Table,
                    columns: vec![col("email", "string")],
                },
            ],
            databases: vec!["shop".into(), "logs".into()],
            ..Default::default()
        }
    }

    fn values(line: &str) -> Vec<String> {
        candidates(&cache(), line, line.len())
            .1
            .into_iter()
            .map(|c| c.value)
            .collect()
    }

    #[test]
    fn statements_and_shell_words() {
        assert_eq!(values("sh"), ["show"]);
        assert_eq!(values("show c"), ["collections"]);
        assert_eq!(values("show d"), ["databases", "dbs"]);
        assert_eq!(values("use sh"), ["shop"]);
        assert_eq!(values("use "), ["logs", "shop"]);
    }

    #[test]
    fn after_db_lists_collections_then_methods() {
        let v = values("db.");
        assert_eq!(&v[..2], ["orders", "users"]);
        assert!(v.contains(&"runCommand".to_string()));
        assert_eq!(values("db.ord"), ["orders"]);
    }

    #[test]
    fn collection_methods_and_chain() {
        assert_eq!(values("db.orders.fi"), ["find", "findOne"]);
        assert_eq!(values("db.getCollection(\"a-b\").cou")[0], "countDocuments");
        assert_eq!(values("db.orders.find({}).so"), ["sort"]);
        assert!(values("db.orders.aggregate([]).s").is_empty());
    }

    #[test]
    fn fields_in_keys_and_operators_after_dollar() {
        assert_eq!(values("db.orders.find({st"), ["status"]);
        assert_eq!(values("db.orders.find({status: 'x', to"), ["total"]);
        assert_eq!(values("db.orders.find({total: {$g")[..2], ["$gt", "$gte"]);
        assert!(values("db.orders.updateOne({}, {$s").contains(&"$set".to_string()));
        assert!(!values("db.orders.find({$s").contains(&"$set".to_string()));
        assert!(values("db.orders.aggregate([{$gr").contains(&"$group".to_string()));
    }

    #[test]
    fn constructors_in_values() {
        assert_eq!(values("db.orders.find({_id: Obj"), ["ObjectId"]);
        assert_eq!(values("db.orders.find({a: ["), Vec::<String>::new());
    }

    #[test]
    fn nothing_inside_strings_and_after_semicolon_resets() {
        assert!(values("db.orders.find({status: 'op").is_empty());
        assert_eq!(values("db.orders.find({}); sho"), ["show"]);
        assert_eq!(values("db.orders.find({status: ';'}).li"), ["limit"]);
    }
}
