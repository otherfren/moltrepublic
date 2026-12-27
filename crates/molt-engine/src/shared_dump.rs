// SPDX-License-Identifier: GPL-3.0-or-later

//! The form of a support dump that leaves this seat
//! (`docs_archive/security/mcp-security.md`, "The support dump"): built from
//! lists of what may leave. A field or log line nobody listed stays here.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

/// What of a JSON value may leave.
enum Keep {
    /// A number, flag, code or member name, or a list of them. An object
    /// nobody described stays.
    Plain,
    /// A relay URL, only if the republic ratified it; an entry naming any
    /// other relay is dropped whole.
    Relay,
    /// These fields of an object, or of every object in a list.
    Of(&'static [(&'static str, Keep)]),
}
use Keep::{Of, Plain, Relay};

const BLOCK_ROW: &[(&str, Keep)] = &[
    ("height", Plain),
    ("hash", Plain),
    ("kind", Plain),
    ("surface", Plain),
    ("op", Plain),
    ("proposal_id", Plain),
    ("signers", Plain),
    ("risk", Plain),
];

const ABANDONED: &[(&str, Keep)] = &[("base_height", Plain), ("by", Plain), ("height", Plain)];

const DIVERGED: &[(&str, Keep)] = &[("peer", Plain), ("since_height", Plain), ("seen_ts", Plain)];

const STATUS: &[(&str, Keep)] = &[
    ("reply", Plain),
    ("member", Plain),
    ("members", Plain),
    ("threshold", Plain),
    (
        "surfaces",
        Of(&[("surface", Plain), ("gated", Plain), ("implemented", Plain), ("applied", Plain), ("pending", Plain)]),
    ),
    ("founded_ts", Plain),
    ("active_1h", Plain),
    ("active_24h", Plain),
    ("active_7d", Plain),
    ("name", Plain),
    ("chat_retention_days", Plain),
    ("thread_retention_days", Plain),
    ("relays", Plain),
    ("missing_relays", Of(&[("url", Relay), ("blocked", Plain)])),
    ("relay_refusals", Of(&[("url", Relay), ("busy", Plain), ("last_refusal_at", Plain)])),
    (
        "relay_size",
        Of(&[
            ("relay_caps", Of(&[("url", Relay), ("cap", Plain), ("missed", Plain)])),
            ("partial_frames", Of(&[("total", Plain)])),
            ("oversize_proposals", Of(&[("id", Plain), ("bytes", Plain), ("relay", Relay), ("cap", Plain)])),
        ]),
    ),
    ("chain_governed", Plain),
    ("below_majority", Plain),
    ("chain_diverged", Of(DIVERGED)),
    ("features", Plain),
    ("vault_enable", Plain),
    ("consulate_mode", Plain),
    ("diplomacy_mode", Plain),
    ("image_budget", Plain),
    ("chain_lag", Of(&[("peers_ahead", Plain), ("silent", Of(&[("member", Plain), ("secs", Plain)])), ("older", Plain)])),
    (
        "chain_sync",
        Of(&[
            ("head_hash", Plain),
            ("catchup_from", Plain),
            ("catchup_since", Plain),
            ("catchup_unheld", Plain),
            ("final_height", Plain),
            ("final_wait", Plain),
            ("final_wait_diverged", Plain),
            ("fork_open", Plain),
            ("fork_candidates", Plain),
            ("fork_lowest", Plain),
            ("fork_highest", Plain),
            ("fork_decisions", Plain),
            (
                "last_fork",
                Of(&[
                    ("peer", Plain),
                    ("height", Plain),
                    ("outcome", Plain),
                    ("mine", Plain),
                    ("theirs", Plain),
                    ("at", Plain),
                ]),
            ),
            ("blob_bytes", Plain),
            ("blob_cap", Plain),
            ("lock_active", Plain),
            ("lock_ballot", Plain),
            ("lock_wait", Plain),
            ("lock_since", Plain),
            ("block_v2", Plain),
            ("block_v2_since", Plain),
            ("block_v2_wait", Plain),
            ("rank_since", Plain),
            ("hold_since", Plain),
            ("final_kept", Of(&[("peer", Plain), ("height", Plain), ("hash", Plain), ("at", Plain)])),
            ("cut_wait", Of(&[("seat", Plain), ("reason", Plain)])),
            ("ahead_peer", Plain),
            ("ahead_height", Plain),
            (
                "refused",
                Of(&[("height", Plain), ("hash", Plain), ("from", Plain), ("rule", Plain), ("at", Plain)]),
            ),
            ("heal_stuck", Of(&[("peer", Plain), ("since", Plain), ("height", Plain), ("rule", Plain)])),
            ("abandoned", Of(ABANDONED)),
            ("seal_waits_on", Plain),
        ]),
    ),
    (
        "inbound_held",
        Of(&[
            ("member", Plain),
            ("missing_seq", Plain),
            ("held", Plain),
            ("since", Plain),
            ("frontier", Plain),
            ("bytes", Plain),
            ("missing", Plain),
            ("from_start", Plain),
            ("remedy", Plain),
            ("known", Plain),
            ("owed_since", Plain),
        ]),
    ),
    ("before_this_device", Plain),
    (
        "bases",
        Of(&[
            (
                "serving",
                Of(&[("kind", Plain), ("to", Plain), ("published", Plain), ("of", Plain), ("gate", Plain), ("at", Plain)]),
            ),
            ("fetch", Of(&[("kind", Plain), ("have", Plain), ("of", Plain), ("at", Plain), ("since", Plain)])),
        ]),
    ),
    ("behind", Plain),
    ("resend_held", Plain),
    ("resend_held_since", Plain),
    (
        "seats",
        Of(&[
            ("member", Plain),
            ("last_seen", Plain),
            ("height", Plain),
            ("signed", Plain),
            ("files", Plain),
            ("dup_streak", Plain),
            ("build", Plain),
            ("head_hash", Plain),
            ("head_height", Plain),
            ("head_ts", Plain),
            ("diverged", Plain),
            ("restore_unfinished", Plain),
            (
                "evidence",
                Of(&[
                    ("out", Plain),
                    ("out_parts", Plain),
                    ("out_total", Plain),
                    ("inbound", Plain),
                    ("in_parts", Plain),
                    ("in_total", Plain),
                    ("blocks", Plain),
                    ("from_height", Plain),
                    ("kind", Plain),
                    ("drops", Plain),
                    ("reason", Plain),
                    ("anchor_outdated", Plain),
                ]),
            ),
            ("acked_floor", Plain),
            ("pins_floor", Plain),
            ("gap_asked_at", Plain),
            ("gap_asked_seq", Plain),
        ]),
    ),
    ("persistent_files", Plain),
    ("evicted", Plain),
    ("restored_elsewhere", Plain),
    ("mls_behind", Plain),
    ("own_log_unreadable", Plain),
    ("mls_epoch", Plain),
    ("open_proposals", Plain),
    ("open_proposals_max", Plain),
    ("effects_waiting", Of(&[("effect", Plain), ("id", Plain), ("height", Plain)])),
];

/// Payloads stay: every member holds the chain, the hashes compare it.
const READ_CHAIN: &[(&str, Keep)] = &[
    ("reply", Plain),
    (
        "blocks",
        Of(&[
            ("height", Plain),
            ("kind", Plain),
            ("surface", Plain),
            ("payload", Of(&[("op", Plain)])),
            ("proposal_id", Plain),
            ("signers", Plain),
            ("ts", Plain),
            ("hash", Plain),
            ("prev", Plain),
        ]),
    ),
    ("diverged", Of(DIVERGED)),
    ("stale_signers", Of(&[("member", Plain), ("last_signed_height", Plain)])),
];

const READ_MEMBERS: &[(&str, Keep)] = &[
    ("reply", Plain),
    (
        "members",
        Of(&[
            ("member", Plain),
            ("id", Plain),
            ("identity_pk", Plain),
            ("last_seen", Plain),
            ("presence", Plain),
            ("open_proposals", Plain),
            ("uploads", Plain),
        ]),
    ),
];

const BRANCH_STATUS: &[(&str, Keep)] = &[
    ("reply", Plain),
    ("rule_m", Plain),
    ("rule_n", Plain),
    ("majority", Plain),
    (
        "forks",
        Of(&[
            ("base_height", Plain),
            ("base_hash", Plain),
            (
                "branches",
                Of(&[
                    ("root_hash", Plain),
                    ("head_height", Plain),
                    ("head_hash", Plain),
                    ("own", Plain),
                    ("blocks", Of(BLOCK_ROW)),
                    ("irreversible", Plain),
                    ("signers", Plain),
                ]),
            ),
            ("shared", Plain),
        ]),
    ),
    (
        "cards",
        Of(&[
            ("id", Plain),
            ("by", Plain),
            ("signers", Plain),
            ("need", Plain),
            ("dropped", Of(BLOCK_ROW)),
            ("digest", Plain),
            ("approved_by_me", Plain),
            ("stale", Plain),
        ]),
    ),
    ("choices", Of(&[("base_height", Plain), ("tip_hash", Plain)])),
    ("incarnation", Plain),
    ("abandoned", Of(ABANDONED)),
];

const LIST_PROPOSALS: &[(&str, Keep)] = &[
    ("reply", Plain),
    ("total", Plain),
    ("next_cursor", Plain),
    (
        "proposals",
        Of(&[
            ("id", Plain),
            ("surface", Plain),
            ("payload", Of(&[("op", Plain)])),
            ("approvals", Plain),
            ("threshold", Plain),
            ("state", Plain),
            ("approved_by_me", Plain),
            ("declined_by_me", Plain),
            ("votes", Of(&[("member", Plain), ("vote", Plain), ("held", Plain)])),
            ("applied_at", Plain),
            ("declined_at", Plain),
            ("declined_by", Plain),
            ("by", Plain),
            ("mine", Plain),
            ("superseded", Plain),
            ("superseded_kind", Plain),
            ("withdrawn", Plain),
            ("pending_completion", Plain),
            ("sealing", Plain),
            ("hold_overridden", Plain),
            ("hold_heard_secs", Plain),
            ("hold_locked", Plain),
            ("sole_files", Plain),
        ]),
    ),
];

/// No settings: they are this seat's host, not the republic's.
const READ_SESSION: &[(&str, Keep)] = &[
    ("reply", Plain),
    ("active_workspace", Plain),
    // cut to the active one first
    (
        "workspaces",
        Of(&[
            ("id", Plain),
            ("name", Plain),
            ("detail", Plain),
            ("synced", Plain),
            ("state", Plain),
            ("last_sync_min", Plain),
            ("sync_queue", Plain),
            ("size_kib", Plain),
            ("members", Of(&[("name", Plain), ("last_seen", Plain), ("state", Plain), ("sync", Plain)])),
        ]),
    ),
    ("relays", Of(&[("url", Relay), ("kind", Plain), ("confirmed", Plain), ("blocked", Plain)])),
    (
        "catchup",
        Of(&[("head", Plain), ("target", Plain), ("rate", Plain), ("asking", Plain), ("fork_candidates", Plain)]),
    ),
    ("net_health", Of(&[("tone", Plain)])),
    ("effects_wait", Of(&[("count", Plain), ("seats", Plain), ("other_branch", Plain)])),
    ("wiki_search", Of(&[("index_state", Plain), ("index_pages", Plain), ("index_bytes", Plain)])),
];

/// The modules that act for the open republic only. The founding, joining,
/// restoring and backing up of another one can run beside it.
const TARGETS: &[&str] = &[
    "molt_engine::chain",
    "molt_engine::net",
    "molt_engine::compaction",
    "molt_engine::effects",
    "molt_engine::events",
    "molt_engine::proposals",
    "molt_engine::vault",
    "molt_engine::wallet_run",
    "molt_engine::wallet_scan",
    "molt_net::file_plane",
    "molt_net::group_runtime",
    "molt_net::mls",
    "molt_net::relay_runtime",
    "molt_net::supervisor",
    "molt_net::trickle",
];

/// Log fields whose value is a number or a flag.
const NUMBERS: &[&str] = &[
    "accepted", "ahead", "attempt", "ballot", "base", "blocks", "bytes", "cap", "cards", "catchup_from", "claimed",
    "connected", "count", "cutoff", "dropped", "epoch", "events", "final_height", "first", "first_seq", "floor", "fork",
    "frames", "from_height", "from_seq", "frontier", "got", "have", "head", "height", "held", "high", "id", "index",
    "known", "last", "last_seq", "len", "max", "missing", "missing_seq", "ms", "of", "own_high", "owed", "parts",
    "peer_head", "peers_ahead", "pieces", "rank", "ranges", "repeated", "retries", "retry_in_ms", "retry_in_s",
    "rounds", "segment", "segments", "sent", "seq", "since", "since_s", "size", "to_height", "total", "total_skipped",
    "upto", "verified", "want", "window_high", "window_s",
];

/// Log fields whose value is a code of this program.
const CODES: &[&str] = &[
    "action", "cause", "gate", "kind", "op", "outcome", "reason", "refusal", "rule", "shape", "stage", "surface", "via",
];

/// Log fields that name members, comma-joined where there are several.
const MEMBERS: &[&str] = &["by", "from", "holder", "member", "peer", "seat", "to"];

/// Log fields that hold a hash; cut to twelve digits.
const HASHES: &[&str] = &["hash", "mine_id", "theirs_id"];

/// What a shared dump may carry.
#[derive(Debug, Default)]
pub struct Shared {
    /// Log entries stamped after this belong to the open republic; `None` =
    /// no log leaves.
    pub since: Option<String>,
    /// The members and their keys.
    pub members: BTreeSet<String>,
    /// The ratified relays.
    pub relays: BTreeSet<String>,
    /// The open republic's id; "" = none is open.
    pub active: String,
}

impl Shared {
    /// The list a state read is cut to; an unknown read keeps nothing.
    fn list(stem: &str) -> &'static [(&'static str, Keep)] {
        match stem {
            "status" => STATUS,
            "read_chain" => READ_CHAIN,
            "read_members" => READ_MEMBERS,
            "branch_status" => BRANCH_STATUS,
            "list_proposals" => LIST_PROPOSALS,
            "read_session" => READ_SESSION,
            _ => &[],
        }
    }

    /// The reads as they may leave.
    pub(crate) fn state(&self, state: &[(&'static str, Vec<u8>)]) -> Vec<(&'static str, Vec<u8>)> {
        state
            .iter()
            .map(|(stem, json)| {
                let mut v: Value = serde_json::from_slice(json).unwrap_or_default();
                if let Some(all) = v.get_mut("workspaces").and_then(Value::as_array_mut) {
                    all.retain(|w| !self.active.is_empty() && w.get("id").and_then(Value::as_str) == Some(self.active.as_str()));
                }
                // a refused read says so; its text may name a path
                let refused = v.get("error").is_some();
                let mut kept = self.fields(&v, Self::list(stem)).unwrap_or_default();
                if refused {
                    kept.insert("error".to_string(), Value::Bool(true));
                }
                (*stem, serde_json::to_vec_pretty(&kept).unwrap_or_else(|_| b"{}".to_vec()))
            })
            .collect()
    }

    /// `None` when `v` is no object, or names a foreign relay.
    fn fields(&self, v: &Value, list: &[(&str, Keep)]) -> Option<Map<String, Value>> {
        let object = v.as_object()?;
        let mut out = Map::new();
        for (name, keep) in list {
            let Some(v) = object.get(*name) else { continue };
            match self.cut(v, keep) {
                Some(v) => {
                    out.insert((*name).to_string(), v);
                }
                None if matches!(keep, Relay) => return None,
                None => {}
            }
        }
        Some(out)
    }

    fn cut(&self, v: &Value, keep: &Keep) -> Option<Value> {
        let each = |all: &[Value]| Value::Array(all.iter().filter_map(|v| self.cut(v, keep)).collect());
        match (keep, v) {
            (_, Value::Null) => Some(Value::Null),
            (Plain | Of(_), Value::Array(all)) => Some(each(all)),
            (Plain, Value::Object(_)) => None,
            (Plain, v) => Some(v.clone()),
            (Relay, v) => v.as_str().filter(|r| self.relays.contains(*r)).map(|_| v.clone()),
            (Of(list), v) => self.fields(v, list).map(Value::Object),
        }
    }

    /// One log line as it may leave: stamp, level, module, message and the
    /// listed fields.
    pub(crate) fn line(&self, line: &str) -> Option<String> {
        molt_core::log_tail::level_of(line)?;
        let (stamp, rest) = line.split_once(' ')?;
        if stamp <= self.since.as_deref()? {
            return None;
        }
        let (level, rest) = rest.trim_start().split_once(' ')?;
        let (target, text) = rest.split_once(": ")?;
        let listed = |t: &&str| target.strip_prefix(*t).is_some_and(|r| r.is_empty() || r.starts_with("::"));
        if !TARGETS.iter().any(listed) {
            return None;
        }
        let (message, fields) = split_fields(text);
        // a message is a constant of this program and holds none of these
        if message.contains(['/', '\\', '"', '@']) {
            return None;
        }
        let mut out = format!("{stamp} {level:>5} {target}: {message}");
        for (key, value) in fields {
            if let Some(value) = self.field(key, value) {
                out.push_str(&format!(" {key}={value}"));
            }
        }
        Some(out)
    }

    fn field(&self, key: &str, value: &str) -> Option<String> {
        let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
        let known = if NUMBERS.contains(&key) {
            value.parse::<i64>().is_ok() || matches!(value, "true" | "false" | "None")
        } else if CODES.contains(&key) {
            let code = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-';
            !value.is_empty() && value.len() <= 40 && value.bytes().all(code)
        } else if MEMBERS.contains(&key) {
            !value.is_empty() && value.split(',').all(|m| self.members.contains(m.trim()))
        } else if HASHES.contains(&key) {
            return (value.len() >= 12 && value.bytes().all(|b| b.is_ascii_hexdigit())).then(|| value[..12].to_string());
        } else {
            key == "relay" && self.relays.contains(value)
        };
        known.then(|| value.to_string())
    }
}

/// A formatted event's message and its `key=value` fields. An unquoted
/// value runs to the next ` key=`.
fn split_fields(text: &str) -> (&str, Vec<(&str, &str)>) {
    let mut starts = Vec::new();
    let bytes = text.as_bytes();
    let mut quoted = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if quoted => i += 1,
            b'"' if quoted => quoted = false,
            // only a value opens a quote
            b'"' if i > 0 && bytes[i - 1] == b'=' => quoted = true,
            b' ' if !quoted => {
                let word = &bytes[i + 1..];
                let n = word.iter().take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || **b == b'_').count();
                if n > 0 && word.get(n) == Some(&b'=') {
                    starts.push((i, i + 1 + n));
                    // the value may open its quote right here
                    i += n;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let message = &text[..starts.first().map_or(text.len(), |s| s.0)];
    let fields = starts
        .iter()
        .enumerate()
        .map(|(n, (at, eq))| {
            let end = starts.get(n + 1).map_or(text.len(), |s| s.0);
            (&text[at + 1..*eq], &text[eq + 1..end])
        })
        .collect();
    (message, fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        Shared {
            since: Some("2026-11-12T10:00:00.000000Z".to_string()),
            members: ["ann", "ben lee"].map(str::to_string).into(),
            relays: ["wss://ours.example"].map(str::to_string).into(),
            active: "w".to_string(),
        }
    }

    fn line(text: &str) -> Option<String> {
        shared().line(&format!("2026-11-12T10:00:01.000000Z  WARN {text}"))
    }

    #[test]
    fn a_log_field_leaves_only_by_name_and_shape() {
        let cases = [
            ("height=4 error=open /srv/x: denied", "height=4"),
            ("height=/srv/x", ""),
            ("peer=ben lee count=2", "peer=ben lee count=2"),
            ("peer=\"ann\" from=zoe", "peer=ann"),
            ("by=ann,ben lee", "by=ann,ben lee"),
            ("by=ann,zoe", ""),
            ("relay=wss://ours.example", "relay=wss://ours.example"),
            ("relay=wss://private.example", ""),
            ("reason=\"stale\" detail=\"a height=9 b\" count=1", "reason=stale count=1"),
            ("reason=no route to host", ""),
            ("hash=0123456789abcdef", "hash=0123456789ab"),
            ("hash=short", ""),
            ("unlisted=1", ""),
        ];
        for (fields, want) in cases {
            let got = line(&format!("molt_engine::net::ingest: held {fields}")).expect("a listed module");
            let want = format!("2026-11-12T10:00:01.000000Z  WARN molt_engine::net::ingest: held {want}");
            assert_eq!(got, want.trim_end(), "{fields}");
        }
    }

    #[test]
    fn a_log_line_leaves_only_from_a_listed_module_and_the_open_republic() {
        for text in [
            "molt_engine::founding: seat joined",
            "molt_engine::backup: backup uploaded",
            "molt_engine::networking: x",
            "hyper::proto: x",
            "dial{relay=x}: molt_engine::net::ingest: x",
            "molt_engine::net::ingest: open /srv/x",
        ] {
            assert_eq!(line(text), None, "{text}");
        }
        let s = shared();
        assert_eq!(s.line("2026-11-12T10:00:00.000000Z  WARN molt_engine::net::ingest: x"), None);
        assert_eq!(s.line("  WARN no stamp"), None);
        let none = Shared { since: None, ..shared() };
        assert_eq!(none.line("2026-11-12T10:00:01.000000Z  WARN molt_engine::net::ingest: x"), None);
    }

    /// A field added to a read later stays here until it is listed.
    #[test]
    fn a_state_field_nobody_listed_stays() {
        let status = serde_json::json!({
            "reply": "status", "member": "ann", "added_later": "x", "members": ["ann", { "path": "/x" }],
            "chain_sync": {
                "final_height": 3, "added_later": 1, "hold_since": 2,
                "final_kept": { "peer": "ann", "height": 3, "hash": "ab12", "at": 9, "added_later": 1 },
            },
            "threshold": { "now_an_object": 1 },
            "missing_relays": [{ "url": "wss://ours.example" }, { "url": "wss://private.example" }],
        });
        let got = shared().state(&[("status", status.to_string().into_bytes()), ("new_read", b"{\"a\":1}".to_vec())]);
        let read = |i: usize| serde_json::from_slice::<Value>(&got[i].1).expect("json");
        assert_eq!(
            read(0),
            serde_json::json!({
                "reply": "status", "member": "ann", "members": ["ann"],
                "chain_sync": {
                    "final_height": 3, "hold_since": 2,
                    "final_kept": { "peer": "ann", "height": 3, "hash": "ab12", "at": 9 },
                },
                "missing_relays": [{ "url": "wss://ours.example" }],
            })
        );
        assert_eq!(read(1), serde_json::json!({}));
        let failed = shared().state(&[("status", b"{\"error\":\"open /srv/x\"}".to_vec())]);
        assert_eq!(serde_json::from_slice::<Value>(&failed[0].1).expect("json"), serde_json::json!({ "error": true }));
    }
}
