// SPDX-License-Identifier: GPL-3.0-or-later

//! The wiki's declared schema, `ontology.yaml` at the root
//! (`docs_archive/wiki/ontology_schema.md`): format version 1, read by a bounded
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
    // a hint for external consumers; parsed so the format is checked
    #[allow(dead_code)]
    pub(crate) folder: Option<String>,
    pub(crate) properties: Vec<String>,
}

/// One `predicates` entry; `None` for `from`/`to` means any type, `None`
/// for a flag means its key is absent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PredicateDef {
    pub(crate) from: Option<Vec<String>>,
    pub(crate) to: Option<Vec<String>>,
    pub(crate) same_type: Option<bool>,
    // external consumers' flags (§3 flag table); parsed so the format is checked
    pub(crate) symmetric: Option<bool>,
    pub(crate) transitive: Option<bool>,
    pub(crate) navigation: Option<bool>,
    pub(crate) locator: Option<bool>,
    pub(crate) text: Option<bool>,
}

impl PredicateDef {
    /// Carries any flag key, `false` included.
    pub(crate) fn flagged(&self) -> bool {
        [self.same_type, self.symmetric, self.transitive, self.navigation, self.locator, self.text]
            .iter()
            .any(Option::is_some)
    }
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

impl Schema {
    /// Predicates declared, and none carries a flag key.
    pub(crate) fn no_flags(&self) -> bool {
        !self.predicates.is_empty() && !self.predicates.values().any(PredicateDef::flagged)
    }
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

/// What an export reports about the schema it ships: the state and its
/// reason, `None` when sound.
pub(crate) fn export_fault(p: &Parsed) -> Option<(&'static str, String)> {
    match p {
        Parsed::Ok(s, _) if s.no_flags() => Some(("no_flags", String::new())),
        Parsed::Ok(..) => None,
        other => Some((other.state(), other.error())),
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
                            "same_type" => def.same_type = Some(flag(v, &here)?),
                            "symmetric" => def.symmetric = Some(flag(v, &here)?),
                            "transitive" => def.transitive = Some(flag(v, &here)?),
                            "navigation" => def.navigation = Some(flag(v, &here)?),
                            "locator" => def.locator = Some(flag(v, &here)?),
                            "text" => def.text = Some(flag(v, &here)?),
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
    let unflagged: Vec<&str> = s.predicates.iter().filter(|(_, d)| !d.flagged()).map(|(p, _)| p.as_str()).collect();
    if !unflagged.is_empty() && !s.no_flags() {
        const SHOW: usize = 10;
        let mut note = format!("no flag: {}", unflagged.iter().take(SHOW).copied().collect::<Vec<_>>().join(", "));
        if unflagged.len() > SHOW {
            note.push_str(&format!(" +{} more", unflagged.len() - SHOW));
        }
        notes.push(note);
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

/// Every header key the schema declares for some page.
fn declared_keys(s: &Schema) -> BTreeSet<&str> {
    let mut keys = base_keys(s);
    keys.extend(s.types.values().flat_map(|t| t.properties.iter().map(String::as_str)));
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

/// The six kinds `wiki_health` reports, in their fixed order.
pub(crate) const KINDS: [&str; 6] = [
    "undeclared_type",
    "undeclared_predicate",
    "undeclared_key",
    "missing_required",
    "invalid_enum",
    "endpoint_type",
];

/// The longest list a cache keeps per kind: the largest `limit`.
const CACHE_CAP: usize = 500;

/// The schema read off one base, and its findings once a graph checked it.
pub(crate) struct Cache {
    /// `(applied_epoch, wiki_rev)` it was read under.
    pub(crate) key: (u64, u64),
    pub(crate) parsed: Parsed,
    pub(crate) findings: Option<Findings>,
}

/// Per kind of [`KINDS`]: the total and the first items.
pub(crate) struct Findings {
    pub(crate) totals: [u64; 6],
    pub(crate) items: [Vec<(String, String)>; 6],
}

impl Findings {
    pub(crate) fn of(found: Vec<Violation>) -> Findings {
        let mut f = Findings { totals: [0; 6], items: Default::default() };
        for v in found {
            let Some(at) = KINDS.iter().position(|k| *k == v.kind) else {
                continue;
            };
            f.totals[at] = f.totals[at].saturating_add(1);
            if f.items[at].len() < CACHE_CAP {
                f.items[at].push((v.path, v.detail));
            }
        }
        f
    }
}

/// One schema violation; `kind` is one of [`KINDS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Violation {
    pub(crate) kind: &'static str,
    pub(crate) path: String,
    pub(crate) detail: String,
}

/// The graph's pages against `s`, each fault once under the kind that
/// names its cause. `only` narrows to those pages; `endpoints` off skips
/// the edge check (a graph without the rest of the wiki).
pub(crate) fn validate(
    s: &Schema,
    g: &super::graph::WikiGraph,
    only: Option<&BTreeSet<String>>,
    endpoints: bool,
) -> Vec<Violation> {
    let base = base_keys(s);
    let mut out = Vec::new();
    for (path, meta) in &g.docs {
        if only.is_some_and(|o| !o.contains(path)) {
            continue;
        }
        let mut push = |kind: &'static str, detail: String| {
            out.push(Violation { kind, path: path.clone(), detail });
        };
        let empty = super::graph::DocHeader::default();
        let header = g.headers.get(path).unwrap_or(&empty);
        let kind = meta.kind.as_deref();
        let def = kind.and_then(|t| s.types.get(t));
        if let (Some(t), None) = (kind, def) {
            push("undeclared_type", format!("type {t}"));
        }
        let mut flagged: BTreeSet<&str> = BTreeSet::new();
        for p in g.claimed_predicates(path) {
            if !s.predicates.contains_key(p) {
                push("undeclared_predicate", format!("predicate {p}"));
                flagged.insert(p);
            }
        }
        // an undeclared type's own keys would all cascade
        if !header.unreadable && (kind.is_none() || def.is_some()) {
            for (key, _) in &header.keys {
                let own = def.is_some_and(|d| d.properties.contains(key));
                if !own && !base.contains(key.as_str()) && !flagged.contains(key.as_str()) {
                    push("undeclared_key", format!("key {key}"));
                }
            }
        }
        if header.unreadable {
            if !s.required.is_empty() {
                push("missing_required", "header unreadable".to_string());
            }
        } else {
            for r in &s.required {
                let exempt = kind.is_some_and(|t| r.except.iter().any(|e| e == t));
                if !exempt && !header.keys.iter().any(|(k, _)| *k == r.key) {
                    push("missing_required", format!("key {}", r.key));
                }
            }
        }
        for (key, values) in &header.keys {
            let Some(allowed) = s.enums.get(key) else {
                continue;
            };
            for value in values.iter().filter(|v| !allowed.contains(v)) {
                push("invalid_enum", format!("{key}: {value}"));
            }
        }
        let Some(src) = kind.filter(|_| endpoints && def.is_some()) else {
            continue;
        };
        let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
        for edge in g.out.get(path).into_iter().flatten() {
            let Some((p, rule)) = edge.predicate.as_deref().and_then(|p| s.predicates.get_key_value(p)) else {
                continue;
            };
            let Some(dst) = g.docs.get(&edge.to).and_then(|m| m.kind.as_deref()) else {
                continue;
            };
            if !s.types.contains_key(dst) || !seen.insert((p.as_str(), edge.to.as_str())) {
                continue;
            }
            let outside = |list: &Option<Vec<String>>, t: &str| list.as_ref().is_some_and(|l| !l.iter().any(|x| x == t));
            if outside(&rule.from, src) || outside(&rule.to, dst) || (rule.same_type == Some(true) && src != dst) {
                push("endpoint_type", format!("{p} -> {} ({dst})", edge.to));
            }
        }
    }
    // pages in path order, each page's faults pushed in KINDS order
    out
}

/// The header keys every page may carry: `type`, the required keys, the
/// global properties and the predicates.
fn base_keys(s: &Schema) -> BTreeSet<&str> {
    let mut keys: BTreeSet<&str> = BTreeSet::from(["type"]);
    keys.extend(s.required.iter().map(|r| r.key.as_str()));
    keys.extend(s.properties.iter().map(String::as_str));
    keys.extend(s.predicates.keys().map(String::as_str));
    keys
}

/// The file an empty wiki starts from: the derivation over no pages.
#[cfg(test)]
pub(crate) const TEMPLATE: &str = "version: 1
required: []
types: {}
properties: [title, aliases, tags]
enums: {}
predicates: {}
plain_link: links_to
link_keys: [stem, alias, title]
";

/// A draft schema the wiki already satisfies: every type, key and
/// predicate in use, no enums, no flags (`docs_archive/wiki/wiki_ontology_schema_plan.md` §6),
/// and a comment naming the flags to add.
pub(crate) fn derive(g: &super::graph::WikiGraph) -> String {
    let declarable = |t: &str| plain_name(t, "").is_ok() && !t.chars().any(char::is_control);
    let mut required: Option<BTreeSet<&str>> = None;
    let mut predicates: BTreeMap<&str, Ends<'_>> = BTreeMap::new();
    // scalar key -> the types using it, `None` for an untyped page
    let mut scalar_use: BTreeMap<&str, BTreeSet<Option<&str>>> = BTreeMap::new();
    let mut folders: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let empty = super::graph::DocHeader::default();
    for (path, meta) in &g.docs {
        let header = g.headers.get(path).unwrap_or(&empty);
        let keys: BTreeSet<&str> = header.keys.iter().map(|(k, _)| k.as_str()).collect();
        required = Some(match required {
            None => keys.clone(),
            Some(r) => r.intersection(&keys).copied().collect(),
        });
        let kind = meta.kind.as_deref().filter(|t| declarable(t));
        if let Some(t) = kind {
            let folder = path.rsplit_once('/').map_or("", |(f, _)| f);
            folders.entry(t).or_default().insert(folder);
        }
        for p in g.claimed_predicates(path) {
            predicates.entry(p).or_default();
        }
        for key in keys.iter().filter(|k| **k != "type") {
            scalar_use.entry(key).or_default().insert(kind);
        }
    }
    // observed end types; one untyped resolved end drops that side
    for (src, edges) in &g.out {
        let from = g.docs.get(src).and_then(|m| m.kind.as_deref()).filter(|t| declarable(t));
        for edge in edges {
            let Some(p) = edge.predicate.as_deref() else {
                continue;
            };
            let to = g.docs.get(&edge.to).and_then(|m| m.kind.as_deref()).filter(|t| declarable(t));
            let Some((froms, tos)) = predicates.get_mut(p) else {
                continue;
            };
            for (side, end) in [(froms, from), (tos, to)] {
                match end {
                    Some(t) => {
                        side.get_or_insert_with(BTreeSet::new).insert(t);
                    }
                    None => *side = Some(BTreeSet::from([UNTYPED])),
                }
            }
        }
    }
    let required = required.unwrap_or_default();
    let mut global: Vec<&str> = ENGINE_KEYS
        .iter()
        .copied()
        .filter(|k| !required.contains(k) && !predicates.contains_key(k))
        .collect();
    let mut own: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (key, users) in &scalar_use {
        if required.contains(key) || predicates.contains_key(key) || ENGINE_KEYS.contains(key) {
            continue;
        }
        match users.iter().collect::<Vec<_>>().as_slice() {
            [Some(t)] => own.entry(t).or_default().push(key),
            _ => global.push(key),
        }
    }
    let mut out = String::from("version: 1\n");
    out.push_str(&format!("required: {}\n", flow_list(required.iter().copied())));
    if folders.is_empty() {
        out.push_str("types: {}\n");
    } else {
        out.push_str("types:\n");
        for (t, in_folders) in &folders {
            let mut fields: Vec<String> = Vec::new();
            if let [one] = in_folders.iter().collect::<Vec<_>>().as_slice() {
                fields.push(format!("folder: {}", name(one)));
            }
            if let Some(keys) = own.get(t) {
                fields.push(format!("properties: {}", flow_list(keys.iter().copied())));
            }
            out.push_str(&format!("  {}: {{{}}}\n", name(t), fields.join(", ")));
        }
    }
    out.push_str(&format!("properties: {}\n", flow_list(global.iter().copied())));
    out.push_str("enums: {}\n");
    if predicates.is_empty() {
        out.push_str("predicates: {}\n");
    } else {
        out.push_str(FLAGS_HINT);
        out.push_str("\npredicates:\n");
        for (p, (from, to)) in &predicates {
            let mut fields: Vec<String> = Vec::new();
            for (side, set) in [("from", from), ("to", to)] {
                if let Some(set) = set.as_ref().filter(|s| !s.contains(UNTYPED)) {
                    fields.push(format!("{side}: {}", flow_list(set.iter().copied())));
                }
            }
            out.push_str(&format!("  {}: {{{}}}\n", name(p), fields.join(", ")));
        }
    }
    if !predicates.contains_key(PLAIN_LINK) {
        out.push_str(&format!("plain_link: {PLAIN_LINK}\n"));
    }
    out.push_str(&format!("link_keys: {}\n", flow_list(ENGINE_LINK_KEYS.iter().copied())));
    out
}

/// The draft's one line on what it cannot infer.
const FLAGS_HINT: &str = "# flags to add per predicate: same_type, symmetric, transitive, navigation, locator, text";

/// A predicate's observed source and target types.
type Ends<'a> = (Option<BTreeSet<&'a str>>, Option<BTreeSet<&'a str>>);

/// Header keys the engine itself reads, declared on every draft.
const ENGINE_KEYS: [&str; 3] = ["title", "aliases", "tags"];
/// The edge type a draft names for links without a predicate.
const PLAIN_LINK: &str = "links_to";
/// Marks a predicate side with an untyped end; no type name can equal it.
const UNTYPED: &str = "";

/// A name as YAML: plain where every reader reads it as this string.
fn name(n: &str) -> String {
    const WORDS: [&str; 11] = ["true", "false", "null", "yes", "no", "on", "off", "y", "n", "~", ""];
    let plain = super::front_matter::key_ok(n) && !WORDS.contains(&n.to_ascii_lowercase().as_str());
    if plain {
        n.to_string()
    } else {
        super::front_matter::yaml_quote(n)
    }
}

fn flow_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    format!("[{}]", items.map(name).collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiki_index::graph::WikiGraph;

    fn graph(docs: &[(&str, &str)]) -> WikiGraph {
        WikiGraph::build(&docs.iter().map(|(p, c)| ((*p).to_string(), (*c).to_string())).collect())
    }

    fn found(schema: &str, docs: &[(&str, &str)]) -> Vec<(&'static str, String, String)> {
        let (s, _) = ok(schema);
        validate(&s, &graph(docs), None, true)
            .into_iter()
            .map(|v| (v.kind, v.path, v.detail))
            .collect()
    }

    fn v(kind: &'static str, path: &str, detail: &str) -> (&'static str, String, String) {
        (kind, path.to_string(), detail.to_string())
    }

    const PEOPLE: &str = "version: 1
required: [type, {key: status, except: [work]}]
types:
  person: {properties: [born]}
  work: {properties: [year]}
properties: [tags]
enums:
  status: [draft, final]
predicates:
  wrote: {from: [person], to: [work]}
  knows: {same_type: true}
";

    #[test]
    fn each_kind_is_found_and_named() {
        let got = found(
            PEOPLE,
            &[
                ("anna.md", "---\ntype: person\nstatus: draft\nborn: 1970\n---\n[[wrote::w.md]] [[knows::w.md]]\n"),
                ("bob.md", "---\ntype: robot\nstatus: final\n---\n"),
                ("cora.md", "---\ntype: person\nstatus: drafty\nyear: 1999\n---\n[[likes::w.md]]\n"),
                ("dora.md", "---\ntype: person\n---\n"),
                ("w.md", "---\ntype: work\nyear: 2019\n---\n[[wrote::anna.md]]\n"),
            ],
        );
        assert_eq!(
            got,
            vec![
                v("endpoint_type", "anna.md", "knows -> w.md (work)"),
                v("undeclared_type", "bob.md", "type robot"),
                v("undeclared_predicate", "cora.md", "predicate likes"),
                v("undeclared_key", "cora.md", "key year"),
                v("invalid_enum", "cora.md", "status: drafty"),
                v("missing_required", "dora.md", "key status"),
                v("endpoint_type", "w.md", "wrote -> anna.md (person)"),
            ]
        );
    }

    #[test]
    fn no_fault_cascades() {
        let got = found(
            PEOPLE,
            &[
                // untyped: the global keys still apply, no edge check
                ("u.md", "---\nstatus: draft\ntags: x\n---\n[[wrote::w.md]]\n"),
                // an undeclared type: its own keys and its edges are not judged
                ("r.md", "---\ntype: robot\nstatus: final\nserial: 7\n---\n[[knows::anna.md]]\n"),
                // dangling: no type to compare
                ("anna.md", "---\ntype: person\nstatus: final\n---\n[[wrote::ghost]]\n"),
                // unreadable: one fault, nothing else read
                ("bad.md", "---\n- x\n---\n"),
                // a header key and the same inline claim are one claim
                ("both.md", "---\ntype: person\nstatus: final\nlikes: \"[[w.md]]\"\n---\n[[likes::w.md]]\n"),
                ("w.md", "---\ntype: work\n---\n"),
            ],
        );
        assert_eq!(
            got,
            vec![
                v("missing_required", "bad.md", "header unreadable"),
                v("undeclared_predicate", "both.md", "predicate likes"),
                v("undeclared_type", "r.md", "type robot"),
                v("missing_required", "u.md", "key type"),
            ]
        );
    }

    fn derived_is_clean(docs: &[(&str, &str)]) -> String {
        let g = graph(docs);
        let text = derive(&g);
        let (s, notes) = match parse(&text) {
            Parsed::Ok(s, notes) => (s, notes),
            other => panic!("the draft does not parse: {other:?}\n{text}"),
        };
        assert!(notes.is_empty(), "{notes:?}\n{text}");
        let left = validate(&s, &g, None, true);
        assert!(left.is_empty(), "{left:?}\n{text}");
        assert_eq!(derive(&g), text, "deterministic");
        text
    }

    #[test]
    fn an_empty_wiki_derives_the_template() {
        assert_eq!(derive(&graph(&[])), TEMPLATE);
        assert!(matches!(parse(TEMPLATE), Parsed::Ok(_, ref n) if n.is_empty()));
    }

    #[test]
    fn a_draft_declares_what_is_in_use() {
        let text = derived_is_clean(&[
            ("people/anna.md", "---\ntype: person\nstatus: draft\nborn: 1970\n---\n[[wrote::works/w.md]]\n"),
            ("people/bob.md", "---\ntype: person\nstatus: final\nsee: x\n---\n"),
            ("works/w.md", "---\ntype: work\nstatus: final\nyear: 2019\nsee: \"[[people/bob.md]]\"\n---\n"),
            ("loose.md", "---\nstatus: draft\nnote: y\n---\n[[mentions::ghost]]\n"),
        ]);
        assert_eq!(
            text,
            "version: 1
required: [status]
types:
  person: {folder: people, properties: [born]}
  work: {folder: works, properties: [year]}
properties: [title, aliases, tags, note]
enums: {}
# flags to add per predicate: same_type, symmetric, transitive, navigation, locator, text
predicates:
  mentions: {}
  see: {from: [work], to: [person]}
  wrote: {from: [person], to: [work]}
plain_link: links_to
link_keys: [stem, alias, title]
"
        );
    }

    #[test]
    fn every_fixture_derives_a_clean_draft() {
        derived_is_clean(&[
            ("anna.md", "---\ntype: person\nstatus: draft\nborn: 1970\n---\n[[wrote::w.md]] [[knows::w.md]]\n"),
            ("bob.md", "---\ntype: robot\nstatus: final\n---\n"),
            ("cora.md", "---\ntype: person\nstatus: drafty\nyear: 1999\n---\n[[likes::w.md]]\n"),
            ("dora.md", "---\ntype: person\n---\n"),
            ("w.md", "---\ntype: work\nyear: 2019\n---\n[[wrote::anna.md]]\n"),
        ]);
        derived_is_clean(&[
            ("u.md", "---\nstatus: draft\ntags: x\n---\n[[wrote::w.md]]\n"),
            ("r.md", "---\ntype: robot\nstatus: final\nserial: 7\n---\n[[knows::anna.md]]\n"),
            ("anna.md", "---\ntype: person\nstatus: final\n---\n[[wrote::ghost]]\n"),
            ("bad.md", "---\n- x\n---\n"),
            ("both.md", "---\ntype: person\nlikes: \"[[w.md]]\"\n---\n[[likes::w.md]]\n"),
            ("w.md", "---\ntype: work\n---\n"),
        ]);
        // pages without a header, linked by markdown, like the GUI's sample
        derived_is_clean(&[
            ("charter.md", "# Charter\n\nSee [glossary](glossary.md) and [relay](decisions/relay.md).\n"),
            ("decisions/relay.md", "# Relay\n\nBack to [charter](charter.md).\n"),
            ("glossary.md", "# Glossary\n\n- Seal - see [charter](charter.md).\n"),
        ]);
        // quoted names, a reserved word, and `links_to` used as a predicate
        derived_is_clean(&[
            ("a.md", "---\ntype: \"Künstler: Maler\"\nnull: 1\n---\n[[links_to::b.md]]\n"),
            ("b.md", "---\ntype: \"true\"\n---\n"),
        ]);
    }

    /// A generated tree: types, folders, keys and predicates spread so
    /// every derivation rule meets mixed cases.
    #[test]
    fn a_generated_tree_derives_a_clean_draft() {
        let kinds = ["person", "work", "place", ""];
        let mut docs: Vec<(String, String)> = Vec::new();
        for i in 0..60usize {
            let kind = kinds[i % 4];
            let mut header = String::new();
            if !kind.is_empty() {
                header.push_str(&format!("type: {kind}\n"));
            }
            header.push_str(&format!("k{}: v{}\n", i % 5, i % 3));
            if i % 7 == 0 {
                header.push_str(&format!("rel{}: \"[[d{}]]\"\n", i % 2, (i + 1) % 60));
            }
            let body = format!("[[p{}::d{}]] [[d{}]]\n", i % 3, (i * 7) % 61, (i * 3) % 60);
            docs.push((format!("f{}/d{i}.md", i % 6), format!("---\n{header}---\n{body}")));
        }
        let refs: Vec<(&str, &str)> = docs.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
        derived_is_clean(&refs);
    }

    /// A patch's pages checked over an overlay of the held graph find what
    /// the whole updated graph finds for them.
    #[test]
    fn an_overlay_checks_touched_pages_like_the_updated_graph() {
        let (s, _) = ok(PEOPLE);
        let base: BTreeMap<String, String> = [
            ("anna.md", "---\ntype: person\nstatus: final\n---\n[[wrote::w.md]]\n"),
            ("bob.md", "---\ntype: person\nstatus: final\n---\n[[knows::anna.md]]\n"),
            ("w.md", "---\ntype: work\n---\n"),
            ("gone.md", "---\ntype: person\nstatus: final\n---\n"),
        ]
        .iter()
        .map(|(p, c)| ((*p).to_string(), (*c).to_string()))
        .collect();
        let held = WikiGraph::build(&base);
        // a new page binds by an alias another touched page brings, anna
        // becomes a work, w turns untyped, gone is deleted
        let after: BTreeMap<String, String> = [
            ("anna.md", "---\ntype: work\nstatus: drafty\n---\n[[wrote::w.md]] [[knows::werk]]\n"),
            ("new.md", "---\ntype: person\naliases: [werk]\nborn: 1\n---\n[[wrote::anna.md]] [[likes::gone.md]]\n"),
            ("w.md", "# untyped\n[[wrote::new.md]]\n"),
        ]
        .iter()
        .map(|(p, c)| ((*p).to_string(), (*c).to_string()))
        .collect();
        let touched: BTreeSet<String> =
            ["anna.md", "new.md", "w.md", "gone.md"].iter().map(|p| (*p).to_string()).collect();
        let mut tree = base.clone();
        tree.remove("gone.md");
        tree.extend(after.clone());
        let mut full = held.clone();
        full.update(&tree, &touched);
        let want = validate(&s, &full, Some(&touched), true);
        assert!(want.len() >= 4, "the fixture must fault: {want:?}");
        assert_eq!(validate(&s, &held.overlay(&after, &touched), Some(&touched), true), want);
    }

    #[test]
    fn only_and_endpoints_narrow_the_check() {
        let (s, _) = ok(PEOPLE);
        let g = graph(&[
            ("anna.md", "---\ntype: person\nstatus: final\n---\n[[knows::w.md]]\n"),
            ("dora.md", "---\ntype: person\n---\n"),
            ("w.md", "---\ntype: work\n---\n"),
        ]);
        assert_eq!(validate(&s, &g, None, true).len(), 2);
        assert!(validate(&s, &g, None, false).iter().all(|v| v.kind != "endpoint_type"));
        let only: BTreeSet<String> = ["dora.md".to_string()].into();
        let got = validate(&s, &g, Some(&only), true);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "dora.md");
    }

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
            PredicateDef { same_type: Some(true), transitive: Some(true), ..PredicateDef::default() }
        );
        assert_eq!(
            s.predicates["held_by"],
            PredicateDef {
                from: Some(strings(&["concept", "principle", "argument"])),
                to: Some(strings(&["person", "school"])),
                ..PredicateDef::default()
            }
        );
        assert_eq!(s.predicates["source"].locator, Some(true));
        assert_eq!(s.predicates["startpunkt"].navigation, Some(true));
        assert_eq!(s.predicates["contrasts_with"].symmetric, Some(true));
        assert_eq!(s.plain_link.as_deref(), Some("links_to"));
        assert_eq!(s.link_keys, strings(&["title", "alias", "stem"]));
        // Q1: the declared order differs from the resolver's, and says so once
        assert_eq!(
            notes,
            strings(&["link_keys: this engine resolves stem, alias, title", "no flag: held_by, topic"])
        );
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

    /// Issue 23: `text` is a format-1 flag, strict like the others.
    #[test]
    fn text_is_a_strict_flag() {
        let (s, notes) = ok("version: 1\npredicates: {author: {text: true}, cites: {text: false}}\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(s.predicates["author"].text, Some(true));
        assert_eq!(s.predicates["cites"].text, Some(false));
        assert_eq!(fault("version: 1\npredicates: {p: {text: yes}}\n"), "predicates.p.text: true or false");
    }

    /// Issue 23: a flag key counts as declared whatever its value; no
    /// predicates is no fault.
    #[test]
    fn no_flags_means_predicates_without_any_flag_key() {
        assert!(ok("version: 1\npredicates: {knows: {}, wrote: {to: [w]}}\ntypes: {w: {}}\n").0.no_flags());
        assert!(!ok("version: 1\npredicates: {knows: {symmetric: false}, wrote: {}}\n").0.no_flags());
        assert!(!ok("version: 1\n").0.no_flags());
        for flag in ["same_type", "symmetric", "transitive", "navigation", "locator", "text"] {
            let (s, _) = ok(&format!("version: 1\npredicates: {{p: {{{flag}: false}}}}\n"));
            assert!(s.predicates["p"].flagged() && !s.no_flags(), "{flag}");
        }
    }

    /// Issue 23: a partly flagged schema lists its unflagged predicates in
    /// one note; all or none flagged adds none.
    #[test]
    fn a_partly_flagged_schema_notes_the_rest_once() {
        let (_, notes) = ok("version: 1\npredicates: {a: {symmetric: true}, b: {}, c: {}}\n");
        assert_eq!(notes, strings(&["no flag: b, c"]));
        assert!(ok("version: 1\npredicates: {a: {}, b: {}}\n").1.is_empty());
        let many: String = (0..12).map(|i| format!("p{i:02}: {{}}, ")).collect();
        let (_, notes) = ok(&format!("version: 1\npredicates: {{{many}f: {{text: true}}}}\n"));
        assert_eq!(notes, strings(&["no flag: p00, p01, p02, p03, p04, p05, p06, p07, p08, p09 +2 more"]));
    }

    /// Issue 23: what an export says about the schema it ships.
    #[test]
    fn the_export_names_each_schema_fault() {
        let f = export_fault;
        assert_eq!(f(&Parsed::Missing), Some(("missing", String::new())));
        assert_eq!(f(&parse("version: 1\ntypes: [\n")).map(|(s, _)| s), Some("unparsable"));
        assert_eq!(f(&parse("version: 2\n")), Some(("unknown_version", "version 2: this build reads 1".to_string())));
        assert_eq!(f(&parse("version: 1\npredicates: {knows: {}}\n")), Some(("no_flags", String::new())));
        assert_eq!(f(&parse("version: 1\npredicates: {knows: {symmetric: false}}\n")), None);
        assert_eq!(f(&parse("version: 1\n")), None);
    }

    /// Issue 23: a draft with predicates names the flags to add, as a
    /// comment, and still parses clean.
    #[test]
    fn a_draft_names_the_flags_to_add() {
        let text = derived_is_clean(&[("a.md", "[[knows::b.md]]\n"), ("b.md", "# B\n")]);
        assert!(text.contains(&format!("{FLAGS_HINT}\npredicates:\n")), "{text}");
        assert!(!derive(&graph(&[("a.md", "# A\n")])).contains('#'));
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
