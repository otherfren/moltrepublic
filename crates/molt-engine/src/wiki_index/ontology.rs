// SPDX-License-Identifier: GPL-3.0-or-later

//! The wiki's declared schema, `ontology.yaml` at the root
//! (`docs/03_wiki_ontology_schema.md`): format version 1, read by a bounded
//! event parser. A local read; the fold and the commitment never look at it.

use std::collections::{BTreeMap, BTreeSet};

/// The one path the schema lives at, case-exact.
pub const PATH: &str = "ontology.yaml";

/// The format version this build reads.
pub(crate) const VERSION: i64 = 1;

/// The order the engine's resolver binds a link name in.
pub(crate) const ENGINE_LINK_KEYS: [&str; 3] = ["stem", "alias", "title"];

/// One `required` entry.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Required {
    pub(crate) key: String,
    /// Page types exempt from this key.
    pub(crate) except: Vec<String>,
}

/// One `types` entry.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TypeDef {
    pub(crate) folder: Option<String>,
    pub(crate) properties: Vec<String>,
}

/// One `predicates` entry; `None` for `from`/`to` means any type.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PredicateDef {
    pub(crate) from: Option<Vec<String>>,
    pub(crate) to: Option<Vec<String>>,
    pub(crate) same_type: bool,
    pub(crate) symmetric: bool,
    pub(crate) transitive: bool,
    pub(crate) navigation: bool,
    pub(crate) locator: bool,
}

/// A parsed format-1 schema.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Schema {
    pub(crate) required: Vec<Required>,
    pub(crate) types: BTreeMap<String, TypeDef>,
    pub(crate) properties: Vec<String>,
    pub(crate) enums: BTreeMap<String, Vec<String>>,
    pub(crate) predicates: BTreeMap<String, PredicateDef>,
    pub(crate) plain_link: Option<String>,
    pub(crate) link_keys: Vec<String>,
}

/// What reading the schema came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// No `ontology.yaml` in the tree.
    Missing,
    /// The first fault.
    Unparsable(String),
    /// An integer `version` other than [`VERSION`].
    UnknownVersion(i64),
    /// A schema, with the notes about what it ignored.
    Ok(Schema, Vec<String>),
}

impl Parsed {
    /// The wire state: `ok`, `missing`, `unparsable`, `unknown_version`.
    pub(crate) fn state(&self) -> &'static str {
        match self {
            Parsed::Missing => "missing",
            Parsed::Unparsable(_) => "unparsable",
            Parsed::UnknownVersion(_) => "unknown_version",
            Parsed::Ok(..) => "ok",
        }
    }

    /// The parse fault or the version seen, else empty.
    pub(crate) fn error(&self) -> String {
        match self {
            Parsed::Unparsable(e) => e.clone(),
            Parsed::UnknownVersion(v) => format!("version {v}: this build reads {VERSION}"),
            Parsed::Missing | Parsed::Ok(..) => String::new(),
        }
    }
}

/// The schema a tree carries.
pub(crate) fn of_tree(tree: &BTreeMap<String, String>) -> Parsed {
    match tree.get(PATH) {
        Some(text) => parse(text),
        None => Parsed::Missing,
    }
}

/// Read one `ontology.yaml`.
pub(crate) fn parse(text: &str) -> Parsed {
    if text.len() > MAX_BYTES {
        return Parsed::Unparsable(format!("over {MAX_BYTES} bytes"));
    }
    let top = match read_tree(text) {
        Ok(Node::Map(entries)) => entries,
        Ok(_) => return Parsed::Unparsable("the schema is one mapping".to_string()),
        Err(e) => return Parsed::Unparsable(e),
    };
    // the version decides before the shape: a later format may look like anything
    match top.iter().find(|(k, _)| k == "version").map(|(_, v)| v) {
        None => return Parsed::Unparsable("version missing".to_string()),
        Some(Node::Scalar(text, true)) => match text.parse::<i64>() {
            Ok(VERSION) => {}
            Ok(v) => return Parsed::UnknownVersion(v),
            Err(_) => return Parsed::Unparsable("version: not an integer".to_string()),
        },
        Some(_) => return Parsed::Unparsable("version: not an integer".to_string()),
    }
    match interpret(&top) {
        Ok((schema, notes)) => Parsed::Ok(schema, notes),
        Err(e) => Parsed::Unparsable(e),
    }
}

/// The size bound, the same as a page header's.
const MAX_BYTES: usize = super::front_matter::MAX_HEADER_BYTES;
/// Top, section, entry, field list.
const MAX_DEPTH: usize = 4;
/// Entries per mapping or sequence.
const MAX_ENTRIES: usize = 1024;
/// A type name or an enum value.
const MAX_NAME_CHARS: usize = 64;

/// The YAML as read: a plain flag on scalars, mappings in written order.
#[derive(Debug)]
enum Node {
    Scalar(String, bool),
    Seq(Vec<Node>),
    Map(Vec<(String, Node)>),
}

use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::scanner::TScalarStyle;

type Events<'a> = Parser<std::str::Chars<'a>>;

fn next_event(p: &mut Events<'_>) -> Result<Event, String> {
    p.next_token().map(|(e, _)| e).map_err(|e| format!("yaml: {e}"))
}

fn read_tree(text: &str) -> Result<Node, String> {
    let mut p = Parser::new_from_str(text);
    if !matches!(next_event(&mut p)?, Event::StreamStart) {
        return Err("not a YAML stream".to_string());
    }
    match next_event(&mut p)? {
        Event::DocumentStart => {}
        _ => return Err("the schema is one mapping".to_string()),
    }
    let first = next_event(&mut p)?;
    let node = read_node(&mut p, first, 1, "")?;
    if !matches!(next_event(&mut p)?, Event::DocumentEnd) {
        return Err("one document only".to_string());
    }
    match next_event(&mut p)? {
        Event::StreamEnd => Ok(node),
        _ => Err("one document only".to_string()),
    }
}

/// One node from its first event; `depth` counts collections, `at` names
/// the enclosing top-level key for a count fault.
fn read_node(p: &mut Events<'_>, first: Event, depth: usize, at: &str) -> Result<Node, String> {
    let refused = || "anchors and tags are refused".to_string();
    let open = |depth: usize| {
        if depth > MAX_DEPTH {
            Err(format!("nested deeper than {MAX_DEPTH} levels"))
        } else {
            Ok(())
        }
    };
    let full = |n: usize| {
        if n >= MAX_ENTRIES {
            Err(if at.is_empty() {
                format!("over {MAX_ENTRIES} entries")
            } else {
                format!("{at}: over {MAX_ENTRIES} entries")
            })
        } else {
            Ok(())
        }
    };
    match first {
        Event::Scalar(text, style, 0, None) => Ok(Node::Scalar(text, style == TScalarStyle::Plain)),
        Event::Alias(_) => Err("aliases are refused".to_string()),
        Event::SequenceStart(0, None) => {
            open(depth)?;
            let mut items = Vec::new();
            loop {
                let ev = next_event(p)?;
                if matches!(ev, Event::SequenceEnd) {
                    return Ok(Node::Seq(items));
                }
                full(items.len())?;
                items.push(read_node(p, ev, depth + 1, at)?);
            }
        }
        Event::MappingStart(0, None) => {
            open(depth)?;
            let mut entries: Vec<(String, Node)> = Vec::new();
            loop {
                let key = match next_event(p)? {
                    Event::MappingEnd => return Ok(Node::Map(entries)),
                    Event::Scalar(text, _, 0, None) => text,
                    Event::Scalar(..) => return Err(refused()),
                    Event::Alias(_) => return Err("aliases are refused".to_string()),
                    _ => return Err("keys are scalars".to_string()),
                };
                if entries.iter().any(|(k, _)| *k == key) {
                    return Err(format!("`{key}` appears twice"));
                }
                full(entries.len())?;
                let inner_at = if depth == 1 { key.clone() } else { at.to_string() };
                let ev = next_event(p)?;
                let value = read_node(p, ev, depth + 1, &inner_at)?;
                entries.push((key, value));
            }
        }
        Event::Scalar(..) | Event::SequenceStart(..) | Event::MappingStart(..) => Err(refused()),
        _ => Err("the schema is one mapping".to_string()),
    }
}

/// A scalar YAML reads as null.
fn is_null(n: &Node) -> bool {
    matches!(n, Node::Scalar(t, true) if t.is_empty() || t == "~" || t == "null")
}

fn scalar<'a>(n: &'a Node, at: &str) -> Result<&'a str, String> {
    match n {
        Node::Scalar(t, _) => Ok(t),
        _ => Err(format!("{at}: a scalar")),
    }
}

fn key_name(n: &str, at: &str) -> Result<String, String> {
    if super::front_matter::key_ok(n) {
        Ok(n.to_string())
    } else {
        Err(format!("{at}: `{n}` is not a key"))
    }
}

fn plain_name(n: &str, at: &str) -> Result<String, String> {
    let chars = n.chars().count();
    if (1..=MAX_NAME_CHARS).contains(&chars) {
        Ok(n.to_string())
    } else {
        Err(format!("{at}: a name of 1 to {MAX_NAME_CHARS} characters"))
    }
}

/// A sequence of scalars, each checked by `name`; null is empty.
fn list(
    n: &Node,
    at: &str,
    name: fn(&str, &str) -> Result<String, String>,
) -> Result<Vec<String>, String> {
    if is_null(n) {
        return Ok(Vec::new());
    }
    let Node::Seq(items) = n else {
        return Err(format!("{at}: a list"));
    };
    items.iter().map(|i| name(scalar(i, at)?, at)).collect()
}

/// A mapping's entries; null is empty.
fn entries<'a>(n: &'a Node, at: &str) -> Result<&'a [(String, Node)], String> {
    match n {
        Node::Map(e) => Ok(e),
        _ if is_null(n) => Ok(&[]),
        _ => Err(format!("{at}: a mapping")),
    }
}

fn flag(n: &Node, at: &str) -> Result<bool, String> {
    match n {
        Node::Scalar(t, true) if t == "true" => Ok(true),
        Node::Scalar(t, true) if t == "false" => Ok(false),
        _ => Err(format!("{at}: true or false")),
    }
}

fn interpret(top: &[(String, Node)]) -> Result<(Schema, Vec<String>), String> {
    let mut s = Schema::default();
    let mut notes: Vec<String> = Vec::new();
    for (key, value) in top {
        match key.as_str() {
            "version" => {}
            "required" => s.required = required(value, &mut notes)?,
            "types" => {
                for (name, entry) in entries(value, "types")? {
                    let name = plain_name(name, "types")?;
                    let at = format!("types.{name}");
                    let mut def = TypeDef::default();
                    for (k, v) in entries(entry, &at)? {
                        match k.as_str() {
                            "folder" => def.folder = Some(scalar(v, &format!("{at}.folder"))?.to_string()),
                            "properties" => def.properties = list(v, &format!("{at}.properties"), key_name)?,
                            other => notes.push(format!("ignored: {at}.{other}")),
                        }
                    }
                    s.types.insert(name, def);
                }
            }
            "properties" => s.properties = list(value, "properties", key_name)?,
            "enums" => {
                for (name, items) in entries(value, "enums")? {
                    let name = key_name(name, "enums")?;
                    let values = list(items, &format!("enums.{name}"), plain_name)?;
                    s.enums.insert(name, values);
                }
            }
            "predicates" => {
                for (name, entry) in entries(value, "predicates")? {
                    let name = key_name(name, "predicates")?;
                    let at = format!("predicates.{name}");
                    let mut def = PredicateDef::default();
                    for (k, v) in entries(entry, &at)? {
                        let here = format!("{at}.{k}");
                        match k.as_str() {
                            "from" => def.from = Some(list(v, &here, plain_name)?),
                            "to" => def.to = Some(list(v, &here, plain_name)?),
                            "same_type" => def.same_type = flag(v, &here)?,
                            "symmetric" => def.symmetric = flag(v, &here)?,
                            "transitive" => def.transitive = flag(v, &here)?,
                            "navigation" => def.navigation = flag(v, &here)?,
                            "locator" => def.locator = flag(v, &here)?,
                            other => notes.push(format!("ignored: {at}.{other}")),
                        }
                    }
                    s.predicates.insert(name, def);
                }
            }
            "plain_link" => s.plain_link = Some(key_name(scalar(value, "plain_link")?, "plain_link")?),
            "link_keys" => s.link_keys = list(value, "link_keys", plain_name)?,
            other => notes.push(format!("ignored: {other}")),
        }
    }
    consistent(&s)?;
    if !s.link_keys.is_empty() && s.link_keys.iter().map(String::as_str).ne(ENGINE_LINK_KEYS) {
        notes.push(format!("link_keys: this engine resolves {}", ENGINE_LINK_KEYS.join(", ")));
    }
    Ok((s, notes))
}

fn required(value: &Node, notes: &mut Vec<String>) -> Result<Vec<Required>, String> {
    if is_null(value) {
        return Ok(Vec::new());
    }
    let Node::Seq(items) = value else {
        return Err("required: a list".to_string());
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Node::Scalar(k, _) => out.push(Required { key: key_name(k, "required")?, except: Vec::new() }),
            Node::Map(fields) => {
                let mut r = Required::default();
                for (k, v) in fields {
                    match k.as_str() {
                        "key" => r.key = key_name(scalar(v, "required")?, "required")?,
                        "except" => r.except = list(v, "required.except", plain_name)?,
                        other => notes.push(format!("ignored: required.{other}")),
                    }
                }
                if r.key.is_empty() {
                    return Err("required: an entry without key".to_string());
                }
                out.push(r);
            }
            Node::Seq(_) => return Err("required: a key or {key, except}".to_string()),
        }
    }
    Ok(out)
}

/// The declared header keys, `type` included.
pub(crate) fn declared_keys(s: &Schema) -> BTreeSet<&str> {
    let mut keys: BTreeSet<&str> = BTreeSet::from(["type"]);
    keys.extend(s.required.iter().map(|r| r.key.as_str()));
    keys.extend(s.properties.iter().map(String::as_str));
    keys.extend(s.types.values().flat_map(|t| t.properties.iter().map(String::as_str)));
    keys.extend(s.predicates.keys().map(String::as_str));
    keys
}

fn consistent(s: &Schema) -> Result<(), String> {
    let known = |t: &String| s.types.contains_key(t);
    for r in &s.required {
        if let Some(t) = r.except.iter().find(|t| !known(t)) {
            return Err(format!("required.{}.except: {t} is not a declared type", r.key));
        }
    }
    for (name, p) in &s.predicates {
        for (side, list) in [("from", &p.from), ("to", &p.to)] {
            if let Some(t) = list.iter().flatten().find(|t| !known(t)) {
                return Err(format!("predicates.{name}.{side}: {t} is not a declared type"));
            }
        }
    }
    let declared = declared_keys(s);
    if let Some(k) = s.enums.keys().find(|k| !declared.contains(k.as_str())) {
        return Err(format!("enums: {k} is not a declared key"));
    }
    if let Some(p) = s.plain_link.as_ref().filter(|p| s.predicates.contains_key(*p)) {
        return Err(format!("plain_link: {p} is a declared predicate"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The issue's example; its `types` list was abbreviated there, so the
    /// types `from`/`to`/`except` name are declared here.
    const EXAMPLE: &str = r#"version: 1

# Front matter keys every page must have.
required:
  - type
  - title
  - aliases
  - summary
  - status
  - lang
  - { key: topic, except: [meta, topic] }

types:
  concept:   { folder: begriffe }
  person:    { folder: personen, properties: [born, died] }
  work:      { folder: werke, properties: [year, original_title, work_lang, edition, license, url, accessed] }
  meta:      { folder: "" }
  topic:     {}
  principle: {}
  argument:  {}
  school:    {}

properties: [tags, perspective, last_reviewed, review_scope]

enums:
  status: [stub, draft, reviewed, stale, contradicted]

predicates:
  is_a:           { same_type: true, transitive: true }
  part_of:        { transitive: true }
  topic:          { to: [topic] }
  contrasts_with: { symmetric: true }
  held_by:        { from: [concept, principle, argument], to: [person, school] }
  source:         { to: [work], locator: true }   # the locator follows the link
  startpunkt:     { navigation: true }

plain_link: links_to

link_keys: [title, alias, stem]
"#;

    fn ok(text: &str) -> (Schema, Vec<String>) {
        match parse(text) {
            Parsed::Ok(s, notes) => (s, notes),
            other => panic!("expected ok, got {other:?}"),
        }
    }

    fn fault(text: &str) -> String {
        match parse(text) {
            Parsed::Unparsable(e) => e,
            other => panic!("expected unparsable for {text:?}, got {other:?}"),
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn the_issue_example_reads_every_field_as_written() {
        let (s, notes) = ok(EXAMPLE);
        assert_eq!(s.required.len(), 7);
        assert_eq!(s.required[0], Required { key: "type".into(), except: vec![] });
        assert_eq!(
            s.required[6],
            Required { key: "topic".into(), except: strings(&["meta", "topic"]) }
        );
        assert_eq!(s.types.len(), 8);
        assert_eq!(
            s.types["person"],
            TypeDef { folder: Some("personen".into()), properties: strings(&["born", "died"]) }
        );
        assert_eq!(s.types["meta"].folder.as_deref(), Some(""));
        assert_eq!(s.types["topic"], TypeDef::default());
        assert_eq!(s.properties, strings(&["tags", "perspective", "last_reviewed", "review_scope"]));
        assert_eq!(s.enums["status"], strings(&["stub", "draft", "reviewed", "stale", "contradicted"]));
        assert_eq!(s.predicates.len(), 7);
        assert_eq!(
            s.predicates["is_a"],
            PredicateDef { same_type: true, transitive: true, ..PredicateDef::default() }
        );
        assert_eq!(
            s.predicates["held_by"],
            PredicateDef {
                from: Some(strings(&["concept", "principle", "argument"])),
                to: Some(strings(&["person", "school"])),
                ..PredicateDef::default()
            }
        );
        assert!(s.predicates["source"].locator);
        assert!(s.predicates["startpunkt"].navigation);
        assert!(s.predicates["contrasts_with"].symmetric);
        assert_eq!(s.plain_link.as_deref(), Some("links_to"));
        assert_eq!(s.link_keys, strings(&["title", "alias", "stem"]));
        // Q1: the declared order differs from the resolver's, and says so once
        assert_eq!(notes, vec!["link_keys: this engine resolves stem, alias, title".to_string()]);
    }

    #[test]
    fn the_engine_order_and_a_minimal_file_carry_no_note() {
        let (s, notes) = ok("version: 1\nlink_keys: [stem, alias, title]\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert!(s.types.is_empty() && s.required.is_empty());
        assert!(ok("version: 1\n").1.is_empty());
    }

    #[test]
    fn unknown_keys_are_ignored_and_noted() {
        let (s, notes) = ok(
            "version: 1\nmappings: {x: y}\ntypes:\n  person: {icon: p, properties: [born]}\npredicates:\n  knows: {weight: 2}\n",
        );
        assert_eq!(s.types["person"].properties, strings(&["born"]));
        assert_eq!(
            notes,
            strings(&["ignored: mappings", "ignored: types.person.icon", "ignored: predicates.knows.weight"])
        );
    }

    #[test]
    fn an_unknown_version_is_refused_and_a_missing_one_is_unparsable() {
        let v2 = parse("version: 2\nwhatever: [[deep]]\n");
        assert_eq!(v2, Parsed::UnknownVersion(2));
        assert_eq!(v2.state(), "unknown_version");
        assert_eq!(v2.error(), "version 2: this build reads 1");
        assert_eq!(fault("types: {}\n"), "version missing");
        assert_eq!(fault("version: one\n"), "version: not an integer");
        assert_eq!(fault("version: \"1\"\n"), "version: not an integer");
        assert_eq!(of_tree(&BTreeMap::new()), Parsed::Missing);
        assert_eq!(Parsed::Missing.state(), "missing");
    }

    #[test]
    fn the_bounds_refuse_with_a_reason() {
        let big = format!("version: 1\n# {}\n", "x".repeat(64 * 1024));
        assert_eq!(fault(&big), "over 65536 bytes");
        assert_eq!(fault("version: 1\nproperties: &a [x]\nenums: {x: *a}\n"), "anchors and tags are refused");
        // an alias needs an anchor, refused above; a bare one is a YAML fault
        assert!(fault("version: 1\nenums: {x: *a}\n").starts_with("yaml: "));
        assert_eq!(fault("version: !!int 1\n"), "anchors and tags are refused");
        assert_eq!(fault("version: 1\nproperties: !!seq [x]\n"), "anchors and tags are refused");
        assert_eq!(
            fault("version: 1\ntypes: {a: {properties: [[x]]}}\n"),
            "nested deeper than 4 levels"
        );
        assert_eq!(fault("version: 1\nversion: 1\n"), "`version` appears twice");
        assert_eq!(fault("version: 1\ntypes: {a: {}, a: {}}\n"), "`a` appears twice");
        assert_eq!(fault("version: 1\n---\nversion: 1\n"), "one document only");
        let many: String = (0..1025).map(|i| format!("  t{i}: {{}}\n")).collect();
        assert_eq!(fault(&format!("version: 1\ntypes:\n{many}")), "types: over 1024 entries");
        let list: String = (0..1025).map(|i| format!("p{i}, ")).collect();
        assert_eq!(fault(&format!("version: 1\nproperties: [{list}]\n")), "properties: over 1024 entries");
        assert_eq!(fault("version: 1\npredicates: {1bad: {}}\n"), "predicates: `1bad` is not a key");
        assert_eq!(fault("version: 1\nproperties: [with space]\n"), "properties: `with space` is not a key");
        assert_eq!(fault("- version\n"), "the schema is one mapping");
        assert!(fault("version: 1\ntypes: [\n").starts_with("yaml: "), "a scanner fault is named");
        assert_eq!(fault("version: 1\npredicates: {p: {same_type: yes}}\n"), "predicates.p.same_type: true or false");
        assert_eq!(
            fault(&format!("version: 1\ntypes: {{{}: {{}}}}\n", "t".repeat(65))),
            "types: a name of 1 to 64 characters"
        );
    }

    #[test]
    fn the_schema_must_agree_with_itself() {
        assert_eq!(
            fault("version: 1\ntypes: {person: {}}\npredicates: {knows: {from: [robot]}}\n"),
            "predicates.knows.from: robot is not a declared type"
        );
        assert_eq!(
            fault("version: 1\npredicates: {knows: {to: [robot]}}\n"),
            "predicates.knows.to: robot is not a declared type"
        );
        assert_eq!(
            fault("version: 1\nrequired: [{key: topic, except: [meta]}]\n"),
            "required.topic.except: meta is not a declared type"
        );
        assert_eq!(fault("version: 1\nenums: {status: [a]}\n"), "enums: status is not a declared key");
        assert_eq!(
            fault("version: 1\npredicates: {links_to: {}}\nplain_link: links_to\n"),
            "plain_link: links_to is a declared predicate"
        );
        // a required key, a type's own property and `type` itself are declared
        let (s, _) = ok(
            "version: 1\nrequired: [status]\ntypes: {work: {properties: [year]}}\nenums: {status: [a], year: [2019], type: [work]}\n",
        );
        assert_eq!(s.enums["year"], strings(&["2019"]));
        // an empty entry reads as no constraints
        let (s, _) = ok("version: 1\ntypes:\n  topic:\npredicates:\n  part_of:\n");
        assert_eq!(s.types["topic"], TypeDef::default());
        assert_eq!(s.predicates["part_of"], PredicateDef::default());
        // a quoted type name is a name like any other
        assert!(ok("version: 1\ntypes: {\"Künstler\": {}}\n").0.types.contains_key("Künstler"));
    }
}
