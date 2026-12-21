//! Reads `.xml` files as a table.
//!
//! The records are the children of the root element when they all share one
//! name and each has attributes or children (`<users><user>…</user>…</users>`);
//! otherwise the root element is the only record. A record's attributes and
//! child elements are its columns. A child element that holds only text is a
//! value; one with attributes or children is kept as JSON text, and so are
//! repeated children (as an array). In JSON text, attributes are named `@name`
//! and the text of an element that has other content is `#text`. A record
//! attribute named like one of its child elements is called `@name`.
//!
//! Text that reads back the same as an integer, a real or a boolean is typed
//! as one; any other text stays text.

use std::path::Path;

use quick_xml::escape::unescape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use serde_json::{Map, Number, Value as Json};

use super::json::JsonTableProvider;
use crate::types::FileError;

/// An element, as read.
#[derive(Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }
}

/// # Errors
///
/// Returns an error if the file cannot be read, is not well-formed XML, or
/// has no records.
pub fn open(path: impl AsRef<Path>) -> Result<JsonTableProvider, FileError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path)?;
    let root = parse(&text).map_err(|e| FileError::Source(format!("{}: {e}", path.display())))?;
    JsonTableProvider::from_objects(records(root), path)
}

fn start(e: &BytesStart) -> Result<Node, String> {
    let name = e.name().as_ref().to_string();
    let mut attrs = Vec::new();
    for a in e.attributes() {
        let a = a.map_err(|e| e.to_string())?;
        let value = a
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|e| e.to_string())?;
        attrs.push((a.key.as_ref().to_string(), value.into_owned()));
    }
    Ok(Node {
        name,
        attrs,
        ..Node::default()
    })
}

/// The document element, with everything under it.
fn parse(text: &str) -> Result<Node, String> {
    let mut reader = Reader::from_str(text);
    let mut stack: Vec<Node> = Vec::new();
    let mut root = None;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("invalid XML at byte {}: {e}", reader.error_position()))?;
        match event {
            Event::Start(e) => stack.push(start(&e)?),
            Event::Empty(e) => close(start(&e)?, &mut stack, &mut root),
            Event::End(_) => {
                let node = stack.pop().ok_or("unbalanced closing tag")?;
                close(node, &mut stack, &mut root);
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                }
            }
            Event::CData(c) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(c.as_ref());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    let raw = format!("&{};", &*r);
                    // An entity the document defines itself is kept as written.
                    top.text
                        .push_str(&unescape(&raw).map_or(raw.clone(), |c| c.into_owned()));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("unclosed element".into());
    }
    root.ok_or_else(|| "no root element".into())
}

fn close(node: Node, stack: &mut [Node], root: &mut Option<Node>) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(node),
        None => *root = Some(node),
    }
}

/// The rows of the document, as objects.
fn records(root: Node) -> Vec<Map<String, Json>> {
    let repeated = !root.children.is_empty()
        && root
            .children
            .iter()
            .all(|c| c.name == root.children[0].name && (!c.attrs.is_empty() || !c.is_leaf()));
    if repeated {
        root.children.iter().map(record).collect()
    } else {
        vec![record(&root)]
    }
}

/// One record: attributes first, then the child elements.
fn record(node: &Node) -> Map<String, Json> {
    let mut out = Map::new();
    let named_by_child = |name: &str| node.children.iter().any(|c| c.name == name);
    for (k, v) in &node.attrs {
        let key = if named_by_child(k) {
            format!("@{k}")
        } else {
            k.clone()
        };
        out.insert(key, scalar(v));
    }
    children_into(&mut out, node);
    out
}

/// The child elements of `node` as members of `out`: repeated names become
/// arrays.
fn children_into(out: &mut Map<String, Json>, node: &Node) {
    let mut seen: Vec<&str> = Vec::new();
    for child in &node.children {
        if seen.contains(&child.name.as_str()) {
            continue;
        }
        seen.push(&child.name);
        let same: Vec<&Node> = node
            .children
            .iter()
            .filter(|c| c.name == child.name)
            .collect();
        let value = if let [one] = same.as_slice() {
            element(one)
        } else {
            Json::Array(same.into_iter().map(element).collect())
        };
        out.insert(child.name.clone(), value);
    }
}

/// An element as a value: its text when it has nothing else.
fn element(node: &Node) -> Json {
    let text = node.text.trim();
    if node.attrs.is_empty() && node.is_leaf() {
        return if text.is_empty() {
            Json::Null
        } else {
            scalar(text)
        };
    }
    let mut obj = Map::new();
    for (k, v) in &node.attrs {
        obj.insert(format!("@{k}"), scalar(v));
    }
    children_into(&mut obj, node);
    if !text.is_empty() {
        obj.insert("#text".into(), scalar(text));
    }
    Json::Object(obj)
}

/// Text as the value it reads back as, when it reads back the same.
fn scalar(text: &str) -> Json {
    if let Ok(i) = text.parse::<i64>()
        && i.to_string() == text
    {
        return Json::Number(i.into());
    }
    if let Ok(f) = text.parse::<f64>()
        && f.is_finite()
        && f.to_string() == text
        && let Some(n) = Number::from_f64(f)
    {
        return Json::Number(n);
    }
    match text {
        "true" => Json::Bool(true),
        "false" => Json::Bool(false),
        _ => Json::String(text.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::TableProvider;
    use crate::types::{DataType, Value};

    fn table(xml: &str) -> JsonTableProvider {
        let f = tempfile::Builder::new().suffix(".xml").tempfile().unwrap();
        std::fs::write(f.path(), xml).unwrap();
        open(f.path()).unwrap()
    }

    fn rows(p: &JsonTableProvider) -> Vec<Vec<Value>> {
        let mut s = p.scan(None, &[]).unwrap();
        let mut out = Vec::new();
        while let Some(b) = s.next_batch().unwrap() {
            out.extend(b.rows.into_iter().map(|r| r.0));
        }
        out
    }

    #[test]
    fn repeated_children_are_rows() {
        let p = table(
            r#"<?xml version="1.0"?>
<users>
  <user id="1"><name>Ann</name><age>30</age></user>
  <user id="2"><name>Bob &amp; Co</name><age>41</age></user>
</users>"#,
        );
        let s = p.schema();
        let names: Vec<_> = s.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["id", "name", "age"]);
        assert_eq!(s.fields[0].data_type, DataType::Int64);
        assert_eq!(s.fields[1].data_type, DataType::Utf8);
        let r = rows(&p);
        assert_eq!(r.len(), 2);
        assert_eq!(r[1][1], Value::utf8("Bob & Co"));
        assert_eq!(r[1][2], Value::Int64(41));
    }

    #[test]
    fn root_with_different_children_is_one_row() {
        let p = table("<config><host>db</host><port>5432</port></config>");
        let r = rows(&p);
        assert_eq!(r, vec![vec![Value::utf8("db"), Value::Int64(5432)]]);
    }

    #[test]
    fn nested_and_repeated_become_json_text() {
        let p =
            table(r#"<r><i><tag>a</tag><tag>b</tag><addr city="X"><zip>1</zip></addr></i></r>"#);
        let r = rows(&p);
        assert_eq!(r[0][0], Value::utf8(r#"["a","b"]"#));
        assert_eq!(r[0][1], Value::utf8(r#"{"@city":"X","zip":1}"#));
    }

    #[test]
    fn text_keeps_its_form_unless_it_reads_back_the_same() {
        let p = table(
            "<r><i><a>007</a><b>1.50</b><c>true</c><d>2.5</d><e/></i><i><a>1</a><b>2</b><c>false</c><d>3</d><e>x</e></i></r>",
        );
        let s = p.schema();
        assert_eq!(s.fields[0].data_type, DataType::Utf8);
        assert_eq!(s.fields[1].data_type, DataType::Utf8);
        assert_eq!(s.fields[2].data_type, DataType::Boolean);
        assert_eq!(s.fields[3].data_type, DataType::Float64);
        assert!(s.fields[4].nullable);
    }

    #[test]
    fn attribute_named_like_a_child_is_prefixed() {
        let p = table(r#"<r><i name="a"><name>b</name></i><i name="c"><name>d</name></i></r>"#);
        let names: Vec<_> = p.schema().fields.iter().map(|f| f.name.clone()).collect();
        assert_eq!(names, ["@name", "name"]);
    }

    #[test]
    fn malformed_xml_is_an_error() {
        let f = tempfile::Builder::new().suffix(".xml").tempfile().unwrap();
        std::fs::write(f.path(), "<a><b></a>").unwrap();
        assert!(open(f.path()).is_err());
    }
}
