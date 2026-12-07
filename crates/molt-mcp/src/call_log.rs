// SPDX-License-Identifier: GPL-3.0-or-later

//! What a tool call leaves in the MCP log (`docs_archive/wiki/wiki_search.md`
//! §11), redacted BEFORE it is stored: the log never holds a secret.

use molt_core::{McpGroup, McpLogEntry, McpOutcome};
use serde_json::Value;

use crate::Scope;

/// What a redacted value reads as.
pub(crate) const REDACTED: &str = "[redacted]";

/// `(tool, field)`: the field never reaches the log, in the call's
/// arguments or its answer, at any depth. `"*"` is every tool. A schema
/// property marked `writeOnly` must be covered here (guard test).
pub(crate) const REDACT: &[(&str, &str)] = &[
    ("*", "mcp_token"),
    ("*", "mcp_read_token"),
    ("*", "s3_secret_key"),
    ("*", "wallet_daemon_login"),
    ("*", "secret_key"),
    ("*", "seed"),
    ("*", "phrase"),
    ("*", "passphrase"),
    ("*", "token"),
    ("restore_start", "secret"),
    ("recover_start", "link"),
    ("join_start", "invite"),
    ("vault_seal", "text"),
    ("vault_read", "text"),
    // a running ritual's invite links, and a minted recovery link on the notice
    ("read_session", "link"),
    ("read_session", "invite"),
    ("read_session", "notice"),
];

/// The tool whose answer is the log itself: its line is kept, its body never.
pub(crate) const READ_LOG_TOOL: &str = "read_mcp_log";

const SHORT_CHARS: usize = 80;

pub(crate) fn redacts(tool: &str, field: &str) -> bool {
    REDACT.iter().any(|(t, f)| (*t == "*" || *t == tool) && *f == field)
}

fn redact(tool: &str, v: &mut Value, found: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (k, child) in o.iter_mut() {
                if redacts(tool, k) {
                    collect_strings(child, found);
                    *child = Value::String(REDACTED.to_string());
                } else {
                    redact(tool, child, found);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| redact(tool, c, found)),
        _ => {}
    }
}

fn collect_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if !s.is_empty() => out.push(s.clone()),
        Value::Object(o) => o.values().for_each(|c| collect_strings(c, out)),
        Value::Array(a) => a.iter().for_each(|c| collect_strings(c, out)),
        _ => {}
    }
}

/// `text` with every secret value it echoes replaced.
fn scrub(mut text: String, secrets: &[String]) -> String {
    for s in secrets {
        if text.contains(s.as_str()) {
            text = text.replace(s.as_str(), REDACTED);
        }
    }
    text
}

fn short_of(tool: &str, args: &Value) -> String {
    let text = match args.get("query").and_then(Value::as_str) {
        Some(q) if tool == "wiki_search" => q.to_string(),
        _ => {
            let mut parts = Vec::new();
            if let Value::Object(o) = args {
                for (k, v) in o {
                    match v {
                        Value::String(s) => parts.push(format!("{k}={s}")),
                        Value::Number(n) => parts.push(format!("{k}={n}")),
                        Value::Bool(b) => parts.push(format!("{k}={b}")),
                        _ => parts.push(k.clone()),
                    }
                }
            }
            parts.join(" ")
        }
    };
    let mut s: String = text.chars().take(SHORT_CHARS).collect();
    if text.chars().count() > SHORT_CHARS {
        s.push('…');
    }
    s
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

/// The log line for one call, every secret gone.
pub(crate) fn entry(scope: Scope, tool: &str, args: &Value, ended: Ended<'_>, at_ms: u64) -> McpLogEntry {
    let mut found = Vec::new();
    let mut args = args.clone();
    redact(tool, &mut args, &mut found);
    let (outcome, text) = match ended {
        Ended::Refused(msg) => (McpOutcome::Refused, msg.to_string()),
        Ended::Done(Ok(text)) => (McpOutcome::Ok, text.clone()),
        Ended::Done(Err(msg)) => (McpOutcome::Error, msg.clone()),
    };
    let bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
    let mut count = None;
    let answer = match serde_json::from_str::<Value>(&text) {
        Ok(mut v) if outcome == McpOutcome::Ok => {
            count = count_of(&v);
            redact(tool, &mut v, &mut found);
            serde_json::to_string(&v).unwrap_or_default()
        }
        _ => text,
    };
    let answer = scrub(answer, &found);
    let args_text = scrub(serde_json::to_string(&args).unwrap_or_default(), &found);
    McpLogEntry {
        seq: 0,
        at_ms,
        group: match scope {
            Scope::Read => McpGroup::Read,
            Scope::Seat => McpGroup::Seat,
        },
        tool: tool.to_string(),
        short: scrub(short_of(tool, &args), &found),
        args: args_text,
        outcome,
        count,
        bytes,
        answer: (tool != READ_LOG_TOOL).then_some(answer),
        cut: false,
    }
}

/// Milliseconds since the epoch.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
