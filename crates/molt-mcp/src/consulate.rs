// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate's member tools (`docs/11_consulate.md`): keys, settings
//! and the switch. All on the seat key.

use molt_core::consulate::{KeyLimits, Limits, ModeValue};
use molt_core::Command;
use serde_json::{from_value, json, Value};

use crate::{opt_str_arg, str_arg, Scope, ToolDef};

const KEY: &str = "the key id, 16 hex (consulate_keys) - never the whole key";

fn limits(what: &str, required: bool) -> Value {
    let n = |what: &str| json!({ "type": "integer", "description": what });
    let mut s = json!({
        "type": "object",
        "description": what,
        "properties": {
            "open": n("open requests, 1..=100"),
            "bytes": n("bytes per request, 1024..=50000000"),
            "per_min": n("new requests per 60 s, 1..=1000"),
            "per_hour": n("new requests per 60 min, 1..=1000"),
            "polls_per_min": n("status and result reads per 60 s, 1..=6000")
        }
    });
    if required {
        s["required"] = json!(["open", "bytes", "per_min", "per_hour", "polls_per_min"]);
    }
    s
}

/// An optional typed argument; a malformed one is refused at the call.
fn opt<T>(args: &Value, name: &str, read: fn(Value) -> serde_json::Result<T>) -> Result<Option<T>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        // serde's text can quote the value
        Some(v) => read(v.clone()).map(Some).map_err(|_| format!("argument `{name}` is malformed")),
    }
}

fn key_only() -> Value {
    json!({ "type": "object", "properties": { "key": { "type": "string", "description": KEY } }, "required": ["key"] })
}

pub(crate) fn tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "consulate_keys",
            command: "consulate_keys",
            scope: Scope::Seat,
            description: "The Consulate's API keys (own and effective limits, stopped here, overlap, to_reveal), the ids of revoked ones, the DAO-wide settings and the switch. Never a secret.",
            schema: || json!({ "type": "object", "properties": {} }),
            build: |_| Ok(Command::ConsulateKeys),
        },
        ToolDef {
            name: "consulate_key_create",
            command: "consulate_key_create",
            scope: Scope::Seat,
            description: "Propose an API key for an external client. Once the vote passed, this seat shows it once: consulate_key_reveal.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "desc": { "type": "string", "description": "internal description, at most 512 bytes; stays in the chain" },
                    "limits": limits("absent field = DAO default", false)
                },
                "required": ["desc"]
            }),
            build: |args| Ok(Command::ConsulateKeyCreate {
                desc: str_arg(args, "desc")?,
                limits: opt::<KeyLimits>(args, "limits", from_value)?.unwrap_or_default(),
            }),
        },
        ToolDef {
            name: "consulate_key_edit",
            command: "consulate_key_edit",
            scope: Scope::Seat,
            description: "Propose another description or other limits for a key. The secret stays.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": KEY },
                    "desc": { "type": "string", "description": "absent = unchanged" },
                    "limits": limits("absent = unchanged; given, it replaces all: absent field = DAO default", false)
                },
                "required": ["key"]
            }),
            build: |args| Ok(Command::ConsulateKeyEdit {
                key: str_arg(args, "key")?,
                desc: opt_str_arg(args, "desc")?,
                limits: opt(args, "limits", from_value)?,
            }),
        },
        ToolDef {
            name: "consulate_key_renew",
            command: "consulate_key_renew",
            scope: Scope::Seat,
            description: "Propose a new secret for a key; its id stays. The old one works for the overlap after the vote. Then consulate_key_reveal. A stolen key is revoked, not renewed.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": KEY },
                    "overlap_secs": { "type": "integer", "description": "0..=604800, default 86400" }
                },
                "required": ["key"]
            }),
            build: |args| Ok(Command::ConsulateKeyRenew {
                key: str_arg(args, "key")?,
                overlap_secs: opt(args, "overlap_secs", from_value)?,
            }),
        },
        ToolDef {
            name: "consulate_key_revoke",
            command: "consulate_key_revoke",
            scope: Scope::Seat,
            description: "Propose revoking a key for good: its open requests close and its results are no longer readable. A seat that approves stops serving it at once.",
            schema: key_only,
            build: |args| Ok(Command::ConsulateKeyRevoke { key: str_arg(args, "key")? }),
        },
        ToolDef {
            name: "consulate_key_reveal",
            command: "consulate_key_reveal",
            scope: Scope::Seat,
            description: "The new secret of a key this seat proposed, once its vote passed. Shown once and erased here; a lost one is renewed. Hand it to the client, post it nowhere.",
            schema: key_only,
            build: |args| Ok(Command::ConsulateKeyReveal { key: str_arg(args, "key")? }),
        },
        ToolDef {
            name: "consulate_settings",
            command: "consulate_settings",
            scope: Scope::Seat,
            description: "Propose the DAO-wide limits and how long closed requests stay.",
            schema: || json!({
                "type": "object",
                "properties": {
                    "limits": limits("absent = unchanged; else every field", true),
                    "retention_secs": { "type": "integer", "description": "3600..=7776000; absent = unchanged" }
                }
            }),
            build: |args| Ok(Command::ConsulateSettings {
                limits: opt::<Limits>(args, "limits", from_value)?,
                retention_secs: opt(args, "retention_secs", from_value)?,
            }),
        },
        ToolDef {
            name: "consulate_mode",
            command: "consulate_mode",
            scope: Scope::Seat,
            description: "Propose switching the Consulate: paused takes no new requests and holds decided answers back; off also discards every open request.",
            schema: || json!({
                "type": "object",
                "properties": { "value": { "type": "string", "enum": ["on", "paused", "off"] } },
                "required": ["value"]
            }),
            build: |args| Ok(Command::ConsulateMode {
                value: opt::<ModeValue>(args, "value", from_value)?.ok_or("`value` is required")?,
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::wallet;
    use crate::{dispatch_tool, Called};
    use molt_core::consulate::KeyText;
    use molt_core::Reply;

    /// Every tool here is the seat's; the read-only key is refused.
    #[tokio::test]
    async fn the_read_key_reaches_no_key_tool() {
        let h = wallet();
        for t in tools() {
            assert_eq!(t.scope, Scope::Seat, "{}", t.name);
            let args = json!({ "key": "0".repeat(16), "desc": "a", "value": "off" });
            let called = dispatch_tool(&h, t.name, &args, Scope::Read).await;
            assert!(matches!(called, Called::Refused), "{} reached the read key", t.name);
        }
    }

    /// Neither the answer that shows a key nor a whole key put where an id,
    /// a description or a chat line belongs reaches the MCP log.
    #[tokio::test]
    async fn the_secret_is_not_logged() {
        let secret = format!("{}_-9x", "aB3".repeat(13));
        let whole = format!("mrk_{}_{secret}", "0123456789abcdef");
        let reply = Reply::ConsulateKey { key: "0123456789abcdef".into(), secret: KeyText(whole.clone()) };
        let body: Result<String, String> = Ok(serde_json::to_string_pretty(&reply).expect("json"));
        assert!(body.as_ref().is_ok_and(|b| b.contains(&secret)), "the caller gets it");
        let args = json!({ "key": "0123456789abcdef" });
        let shown = crate::call_log::entry(Scope::Seat, "consulate_key_reveal", &args, crate::call_log::Ended::Done(&body), 1);
        let shown = serde_json::to_string(&shown).expect("json");
        assert!(shown.contains("consulate_key_reveal") && !shown.contains(&secret), "{shown}");

        let h = wallet();
        for (tool, args) in [
            ("consulate_key_reveal", json!({ "key": whole })),
            ("consulate_key_revoke", json!({ "key": whole })),
            ("consulate_key_create", json!({ "desc": format!("for {whole}") })),
            ("chat_send", json!({ "body": format!("take {whole}") })),
            ("consulate_mode", json!({ "value": whole })),
        ] {
            let _ = dispatch_tool(&h, tool, &args, Scope::Seat).await;
        }
        let log = h.execute(Command::ReadMcpLog { group: None, tool: None, limit: 0, since_seq: 0, before_seq: 0 }).await.expect("log");
        let log = serde_json::to_string(&log).expect("json");
        assert!(log.contains("chat_send") && log.contains("mrk_0123456789abcdef_[redacted]"), "{log}");
        // a cut-off line would still show the start
        assert!(!log.contains(&secret[..8]), "{log}");
    }

    #[test]
    fn malformed_arguments_are_refused_at_the_call() {
        let build = |name: &str, args: Value| (tools().into_iter().find(|t| t.name == name).expect("listed").build)(&args);
        for (name, args) in [
            ("consulate_key_create", json!({ "desc": "a", "limits": { "opne": 1 } })),
            ("consulate_key_renew", json!({ "key": "a", "overlap_secs": -1 })),
            ("consulate_settings", json!({ "limits": { "open": 1 } })),
            ("consulate_mode", json!({ "value": "gone" })),
            ("consulate_mode", json!({})),
        ] {
            assert!(build(name, args.clone()).is_err(), "{name} {args}");
        }
        let edit = build("consulate_key_edit", json!({ "key": "a", "limits": { "open": 1 } })).expect("built");
        assert!(matches!(edit, Command::ConsulateKeyEdit { desc: None, limits: Some(KeyLimits { open: Some(1), bytes: None, .. }), .. }));
    }
}
