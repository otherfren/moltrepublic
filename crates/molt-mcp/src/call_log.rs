// SPDX-License-Identifier: GPL-3.0-or-later

//! What a tool call leaves in the MCP log (`docs_archive/wiki/wiki_search.md`
//! §11), redacted BEFORE it is stored: the log never holds a secret.
//!
//! Arguments are walked against the tool's own schema: a declared field is
//! kept unless a rule names it, an undeclared one keeps its name only, and a
//! free-form object the schema leaves open (a page's header) is content and
//! kept as written. Answers have no schema: the rules apply to the reply's
//! structure, and the fields that carry user documents are not descended.

use molt_core::{McpGroup, McpLogEntry, McpOutcome};
use serde_json::Value;

use crate::Scope;

/// What a redacted value reads as.
pub(crate) const REDACTED: &str = "[redacted]";
/// What an argument value the log does not keep reads as.
const OMITTED: &str = "[omitted]";

/// `(tool, field)`: the argument never reaches the log. `"*"` is every
/// tool. A schema property marked `writeOnly` must be covered (guard test).
pub(crate) const REDACT: &[(&str, &str)] = &[
    ("*", "mcp_token"),
    ("*", "mcp_read_token"),
    ("*", "mcp_check_token"),
    ("*", "s3_secret_key"),
    ("*", "wallet_daemon_login"),
    ("*", "secret_key"),
    ("*", "seed"),
    ("*", "phrase"),
    ("*", "passphrase"),
    ("*", "token"),
    ("*", "invite"),
    ("*", "secret"),
    ("*", "link"),
    ("vault_seal", "text"),
    // what a client wrote, or what may quote it
    ("consulate_list", "search"),
    ("consulate_answer", "text"),
    ("consulate_answer", "json"),
    ("consulate_send", "text"),
    ("consulate_send", "json"),
    ("consulate_reply", "text"),
    ("consulate_reply", "files"),
    ("consulate_note", "text"),
    ("consulate_customers", "search"),
    ("consulate_customers_add", "addresses"),
    ("consulate_customers_add", "people"),
    ("consulate_customers_import", "path"),
    // a token or a whole API key pasted by mistake
    ("consulate_bot_create", "account"),
    ("consulate_bot_create", "machine"),
    ("consulate_bot_edit", "machine"),
    ("consulate_answer", "files"),
    ("consulate_send", "files"),
    ("external_file_add", "path"),
    ("external_file_add", "name"),
    ("external_file_save", "dest"),
    // what a partner DAO wrote or calls itself, or what may quote it
    ("diplomacy_list", "search"),
    ("diplomacy_message", "text"),
    ("diplomacy_message", "json"),
    ("diplomacy_message", "files"),
    ("diplomacy_contact_propose", "name"),
    ("approve", "note"),
    ("decline", "note"),
    ("withdraw", "note"),
];

/// `(reply, field)`: the answer field never reaches the log; the `"*"`
/// argument rules apply to answers as well.
const REDACT_ANSWER: &[(&str, &str)] = &[
    ("vault_text", "text"),
    ("session", "notice"),
    ("consulate_list", "external"),
    ("consulate_list", "preview"),
    ("consulate_list", "name"),
    ("consulate_list", "mime"),
    ("consulate_item", "external"),
    ("consulate_item", "preview"),
    ("consulate_item", "text"),
    ("consulate_item", "json"),
    ("consulate_item", "versions"),
    ("consulate_item", "name"),
    ("consulate_item", "mime"),
    ("consulate_bots", "addresses"),
    ("consulate_bots", "people"),
    ("consulate_customers", "address"),
    ("consulate_customer", "address"),
    ("consulate_customers", "listed_name"),
    ("consulate_customer", "listed_name"),
    ("consulate_customers", "external"),
    ("consulate_customer", "external"),
    ("consulate_customer", "text"),
    ("consulate_customer", "reason"),
    ("consulate_customer", "reference"),
    ("consulate_customer", "provider_event"),
    ("consulate_customer", "name"),
    ("consulate_customer", "mime"),
    ("external_file", "name"),
    ("external_file_saved", "path"),
    ("diplomacy_contacts", "external"),
    ("diplomacy_contacts", "text"),
    ("diplomacy_contacts", "json"),
    ("diplomacy_contacts", "name"),
    ("diplomacy_contacts", "mime"),
    ("diplomacy_contacts", "urls"),
    ("diplomacy_draft", "urls"),
    ("diplomacy_draft", "external"),
    ("diplomacy_list", "external"),
    ("diplomacy_list", "text"),
    ("diplomacy_list", "json"),
    ("diplomacy_list", "name"),
    ("diplomacy_list", "mime"),
    ("diplomacy_message", "external"),
    ("diplomacy_message", "text"),
    ("diplomacy_message", "json"),
    ("diplomacy_message", "name"),
    ("diplomacy_message", "mime"),
    ("ui_state", "chat_last"),
];

/// A post or file for a request's thread or a card's, which may quote a client
/// or a partner.
fn may_quote(tool: &str, args: &Value) -> bool {
    let channel = args.get("channel");
    let at = |key: &str| channel.and_then(|c| c.get(key)).and_then(Value::as_str).unwrap_or_default();
    ["chat_send", "share_file"].contains(&tool) && (at("kind") == "patch" || at("name").trim_start().starts_with("request:"))
}

/// The chat rows the engine marks as being about a text from outside go whole.
fn drop_external_rows(v: &mut Value) {
    for row in v.get_mut("applied").and_then(Value::as_array_mut).into_iter().flatten() {
        if row.get("external") == Some(&Value::Bool(true)) {
            *row = Value::String(REDACTED.to_string());
        }
    }
}

/// A shared file's name goes, and the path it was saved under: it may come
/// from a client, and the log outlives what the check says of it.
fn drop_file_names(v: &mut Value, found: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            if ["checksum", "hex", "holders"].iter().any(|k| o.contains_key(*k)) {
                for key in ["name", "download", "local"] {
                    if let Some(child) = o.get_mut(key).filter(|c| !c.is_null()) {
                        collect_strings(child.get("path").unwrap_or(if key == "name" { child } else { &Value::Null }), found);
                        *child = Value::String(REDACTED.to_string());
                    }
                }
            }
            o.values_mut().for_each(|c| drop_file_names(c, found));
        }
        Value::Array(a) => a.iter_mut().for_each(|c| drop_file_names(c, found)),
        _ => {}
    }
}

/// The name in a vote on a partner goes: it may be the partner's own word.
fn drop_partner_names(v: &mut Value, found: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            if o.get("op").and_then(Value::as_str) == Some("contact") && o.contains_key("nonce") {
                if let Some(name) = o.get_mut("name") {
                    collect_strings(name, found);
                    *name = Value::String(REDACTED.to_string());
                }
            }
            o.values_mut().for_each(|c| drop_partner_names(c, found));
        }
        Value::Array(a) => a.iter_mut().for_each(|c| drop_partner_names(c, found)),
        _ => {}
    }
}

/// Answer fields that hold user documents or proposal payloads: their keys
/// are content (a header key named `token`), so no rule applies inside.
const DOCUMENT_FIELDS: &[&str] = &["props", "payload", "applied", "value", "args", "terms", "reactions"];

/// `(tool, field)`: operator-written free text, kept only as its start.
const PREFIX_ONLY: &[(&str, &str)] = &[("test_wake", "command"), ("test_check", "command")];
const PREFIX_CHARS: usize = 12;

/// Query parameters that carry a credential.
const CREDENTIAL_PARAMS: &[&str] = &[
    "token",
    "access_token",
    "auth",
    "key",
    "apikey",
    "api_key",
    "password",
    "pass",
    "secret",
    "sig",
    "signature",
    "credential",
    "x-amz-signature",
    "x-amz-credential",
    "x-amz-security-token",
];

/// A redacted value shorter than this is not scrubbed from the rest: it
/// would blank common words.
const MIN_ECHO: usize = 8;

/// The tool whose answer is the log itself: its line is kept, its body never.
pub(crate) const READ_LOG_TOOL: &str = "read_mcp_log";

const SHORT_CHARS: usize = 80;
const TOOL_CHARS: usize = 64;

pub(crate) fn redacts(tool: &str, field: &str) -> bool {
    REDACT.iter().any(|(t, f)| (*t == "*" || *t == tool) && *f == field)
}

fn redacts_answer(reply: &str, field: &str) -> bool {
    redacts("", field) || REDACT_ANSWER.iter().any(|(r, f)| *r == reply && *f == field)
}

fn collect_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if !s.is_empty() => out.push(s.clone()),
        Value::Object(o) => o.values().for_each(|c| collect_strings(c, out)),
        Value::Array(a) => a.iter().for_each(|c| collect_strings(c, out)),
        _ => {}
    }
}

/// A URL's userinfo and credential parameters, replaced.
fn scrub_url(s: &mut String, found: &mut Vec<String>) {
    if !s.contains("://") {
        return;
    }
    let Ok(mut url) = url::Url::parse(s) else { return };
    if url.host().is_none() {
        return;
    }
    let mut changed = false;
    if !url.username().is_empty() {
        found.push(url.username().to_string());
        changed |= url.set_username("redacted").is_ok();
    }
    if let Some(p) = url.password().map(str::to_string) {
        found.push(p);
        changed |= url.set_password(Some("redacted")).is_ok();
    }
    let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    if pairs.iter().any(|(k, _)| CREDENTIAL_PARAMS.contains(&k.to_ascii_lowercase().as_str())) {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &pairs {
            if CREDENTIAL_PARAMS.contains(&k.to_ascii_lowercase().as_str()) {
                found.push(v.clone());
                q.append_pair(k, "redacted");
            } else {
                q.append_pair(k, v);
            }
        }
        url.set_query(Some(&q.finish()));
        changed = true;
    }
    if changed {
        *s = url.to_string();
    }
}

fn scrub_urls(v: &mut Value, found: &mut Vec<String>) {
    match v {
        Value::String(s) => scrub_url(s, found),
        Value::Object(o) => o.values_mut().for_each(|c| scrub_urls(c, found)),
        Value::Array(a) => a.iter_mut().for_each(|c| scrub_urls(c, found)),
        _ => {}
    }
}

/// The property schemas an object schema declares, through its alternatives.
fn declared<'a>(schema: &'a Value, out: &mut Vec<(&'a str, &'a Value)>) {
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        out.extend(props.iter().map(|(k, v)| (k.as_str(), v)));
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        for alt in schema.get(key).and_then(Value::as_array).into_iter().flatten() {
            declared(alt, out);
        }
    }
}

fn prefix(s: &str) -> String {
    let mut out: String = s.chars().take(PREFIX_CHARS).collect();
    if s.chars().count() > PREFIX_CHARS {
        out.push('…');
    }
    out
}

/// Arguments against the tool's schema; at the `root` an object schema
/// without properties declares no arguments, below it a free-form object.
fn redact_args(tool: &str, v: &mut Value, schema: &Value, root: bool, found: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            let mut props = Vec::new();
            declared(schema, &mut props);
            if props.is_empty() && !root {
                // a free-form object: content, kept as written
                scrub_urls(v, found);
                return;
            }
            let open = schema.get("additionalProperties").is_some_and(|a| a != &Value::Bool(false));
            for (k, child) in o.iter_mut() {
                match props.iter().find(|(name, _)| *name == k.as_str()) {
                    Some(_) if redacts(tool, k) => {
                        collect_strings(child, found);
                        *child = Value::String(REDACTED.to_string());
                    }
                    Some(_) if PREFIX_ONLY.iter().any(|(t, f)| *t == tool && *f == k.as_str()) => {
                        if let Value::String(s) = child {
                            *s = prefix(s);
                        }
                    }
                    Some((_, sub)) => redact_args(tool, child, sub, false, found),
                    None if open => scrub_urls(child, found),
                    None => {
                        collect_strings(child, found);
                        *child = Value::String(OMITTED.to_string());
                    }
                }
            }
        }
        Value::Array(a) => {
            let items = schema.get("items").cloned().unwrap_or(Value::Null);
            a.iter_mut().for_each(|c| redact_args(tool, c, &items, false, found));
        }
        Value::String(s) => scrub_url(s, found),
        _ => {}
    }
}

/// Names only: every value replaced.
fn keys_only(v: &mut Value, found: &mut Vec<String>) {
    collect_strings(v, found);
    match v {
        Value::Object(o) => o.values_mut().for_each(|c| *c = Value::String(OMITTED.to_string())),
        other => *other = Value::String(OMITTED.to_string()),
    }
}

fn redact_answer(reply: &str, v: &mut Value, found: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (k, child) in o.iter_mut() {
                if redacts_answer(reply, k) {
                    collect_strings(child, found);
                    *child = Value::String(REDACTED.to_string());
                } else if DOCUMENT_FIELDS.contains(&k.as_str()) {
                    scrub_urls(child, found);
                } else {
                    redact_answer(reply, child, found);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| redact_answer(reply, c, found)),
        Value::String(s) => scrub_url(s, found),
        _ => {}
    }
}

/// `text` with every redacted value it echoes replaced, raw or JSON-escaped,
/// and every Consulate API key and invitation link, wherever a caller put one.
fn scrub(mut text: String, secrets: &[String]) -> String {
    for s in secrets.iter().filter(|s| s.len() >= MIN_ECHO) {
        if text.contains(s.as_str()) {
            text = text.replace(s.as_str(), REDACTED);
        }
        let escaped = serde_json::to_string(s).unwrap_or_default();
        let escaped = escaped.trim_matches('"');
        if escaped != s && text.contains(escaped) {
            text = text.replace(escaped, REDACTED);
        }
    }
    let text = molt_core::diplomacy::redact_links(&text).unwrap_or(text);
    molt_core::consulate::redact_keys(&text).unwrap_or(text)
}

/// Control and bidi characters as visible escapes: a client's text cannot
/// fake a line or reorder one.
pub fn printable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {
                out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

fn capped(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

fn short_of(tool: &str, args: &Value) -> String {
    let text = match args.get("query").and_then(Value::as_str) {
        Some(q) if tool == "wiki_search" => q.to_string(),
        _ => {
            let mut parts = Vec::new();
            if let Value::Object(o) = args {
                for (k, v) in o {
                    match v {
                        Value::String(s) => parts.push(format!("{k}={}", capped(s, SHORT_CHARS))),
                        Value::Number(n) => parts.push(format!("{k}={n}")),
                        Value::Bool(b) => parts.push(format!("{k}={b}")),
                        _ => parts.push(k.clone()),
                    }
                    if parts.len() > 8 {
                        break;
                    }
                }
            }
            parts.join(" ")
        }
    };
    printable(&capped(&text, SHORT_CHARS))
}

/// The length of the answer's top-level list, when it has exactly one.
fn count_of(answer: &Value) -> Option<u64> {
    let mut lists = answer.as_object()?.values().filter_map(Value::as_array);
    match (lists.next(), lists.next()) {
        (Some(one), None) => u64::try_from(one.len()).ok(),
        _ => None,
    }
}

/// How the call ended, before redaction.
pub(crate) enum Ended<'a> {
    /// The key does not carry the tool.
    Refused(&'a str),
    /// The tool answered: the pretty JSON text, or its error text.
    Done(&'a Result<String, String>),
}

impl Ended<'_> {
    fn outcome(&self) -> McpOutcome {
        match self {
            Self::Refused(_) => McpOutcome::Refused,
            Self::Done(Ok(_)) => McpOutcome::Ok,
            Self::Done(Err(_)) => McpOutcome::Error,
        }
    }
}

fn group_of(scope: Scope) -> McpGroup {
    match scope {
        Scope::Read => McpGroup::Read,
        Scope::Seat => McpGroup::Seat,
        Scope::Checker => McpGroup::Checker,
    }
}

/// The log line for one call, every secret gone; of the checker's tools and
/// calls only that they were made.
pub(crate) fn entry(scope: Scope, tool: &str, args: &Value, ended: Ended<'_>, at_ms: u64) -> McpLogEntry {
    let mut found = Vec::new();
    let mut args = args.clone();
    let quotes = may_quote(tool, &args);
    // posts into whichever chat the window shows
    if let (true, Some(body)) = (tool == "ui_action", args.pointer_mut("/args/body")) {
        collect_strings(body, &mut found);
        *body = Value::String(REDACTED.to_string());
    }
    // its own commands say what may be kept
    let own = ["diplomacy", "consulate"].iter().any(|s| args.get("surface").and_then(Value::as_str) == Some(s));
    if let (true, Some(payload)) = (tool == "propose" && own, args.get_mut("payload")) {
        collect_strings(payload, &mut found);
        *payload = Value::String(REDACTED.to_string());
    }
    let def = crate::tools().into_iter().find(|t| t.name == tool);
    // whoever steers the checker could write a text into any of it, and digest
    // and length let a guess at a withheld text be tried
    if scope == Scope::Checker || def.as_ref().is_some_and(|d| d.scope == Scope::Checker) {
        return McpLogEntry {
            seq: 0,
            at_ms,
            group: group_of(scope),
            tool: if def.is_some() { tool } else { OMITTED }.to_string(),
            short: String::new(),
            args: String::new(),
            outcome: ended.outcome(),
            count: None,
            bytes: 0,
            answer: None,
            cut: false,
        };
    }
    let parsed = def.as_ref().is_some_and(|d| (d.build)(&args).is_ok());
    match (&ended, def) {
        (Ended::Done(_), Some(d)) if parsed => redact_args(tool, &mut args, &(d.schema)(), true, &mut found),
        _ => keys_only(&mut args, &mut found),
    }
    for key in ["body", "path"] {
        if let (true, Some(body)) = (quotes, args.get_mut(key)) {
            collect_strings(body, &mut found);
            *body = Value::String(REDACTED.to_string());
        }
    }
    let outcome = ended.outcome();
    let text = match ended {
        Ended::Refused(msg) => msg,
        Ended::Done(Ok(text) | Err(text)) => text.as_str(),
    };
    let bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
    let mut count = None;
    let answer = if tool == READ_LOG_TOOL {
        None
    } else {
        let kept = match serde_json::from_str::<Value>(text) {
            Ok(mut v) if outcome == McpOutcome::Ok => {
                count = count_of(&v);
                let reply = v.get("reply").and_then(Value::as_str).unwrap_or_default().to_string();
                drop_external_rows(&mut v);
                drop_file_names(&mut v, &mut found);
                drop_partner_names(&mut v, &mut found);
                redact_answer(&reply, &mut v, &mut found);
                serde_json::to_string(&v).unwrap_or_default()
            }
            _ => text.to_string(),
        };
        Some(scrub(kept, &found))
    };
    McpLogEntry {
        seq: 0,
        at_ms,
        group: group_of(scope),
        tool: printable(&capped(&scrub(tool.to_string(), &found), TOOL_CHARS)),
        short: scrub(short_of(tool, &args), &found),
        args: scrub(serde_json::to_string(&args).unwrap_or_default(), &found),
        outcome,
        count,
        bytes,
        answer,
        cut: false,
    }
}

/// Milliseconds since the epoch.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
