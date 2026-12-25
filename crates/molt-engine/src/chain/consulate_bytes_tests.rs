// SPDX-License-Identifier: GPL-3.0-or-later

//! Every signed and hashed byte of a republic with the Consulate and
//! without bots, as v0.2.1 made them.

use molt_core::chain::{BLOCK_V2_FEATURE, CONSULATE_FEATURE};
use molt_core::Surface;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::test_support::*;
use super::*;

/// The blocks, the cuts at every height, and one seat's projection. Taken
/// from v0.2.1; a change here strands live republics.
const PINS: [&str; 3] = [
    "0b5f3836ed43b1963158ded7dcef2f00cf005bae2e2fad010a1a349cb04f17d6",
    "5eb7142579a767c8032242d86d8a670d0126fa33bd2c82e05ba33036a469f88e",
    "5025977ac4554715abc0b98a9f32cebc37fe928ceef84dbdb716a217316f350d",
];

fn key(k: u64, rev: u32, gen: u32, pk: u64, past: &[u64]) -> Value {
    let past: Vec<String> = past.iter().map(|p| format!("{p:064x}")).collect();
    json!({
        "op": "key_set", "key": format!("{k:016x}"), "rev": rev, "gen": gen, "pk": format!("{pk:064x}"),
        "past": past, "overlap_secs": 60, "desc": "one\ntwo",
        "limits": { "open": 7, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
    })
}

fn on(op: &str, request: u64, key: u64) -> Value {
    let mut p = json!({ "op": op, "request": format!("{request:064x}"), "key": format!("{key:016x}") });
    if op != "discard" {
        p["version"] = json!(format!("{:064x}", request + 0x100));
    }
    p
}

/// Every operation, with void ones, and enough decisions to drop some.
fn history() -> Vec<Value> {
    let mut out = vec![
        key(1, 1, 1, 1, &[]),
        key(2, 1, 1, 2, &[]),
        key(1, 2, 2, 3, &[1]),
        key(1, 2, 2, 4, &[1]),
        json!({ "op": "settings", "rev": 1, "retention_secs": 3600,
            "limits": { "open": 5, "bytes": 65536, "per_min": 5, "per_hour": 20, "polls_per_min": 60 } }),
        on("approach", 1, 1),
        on("answer", 1, 1),
        on("discard", 1, 1),
        json!({ "op": "message", "id": format!("{:064x}", 9), "key": format!("{:016x}", 2) }),
        json!({ "op": "mode", "rev": 1, "value": "off", "off_rev": 1 }),
        on("answer", 2, 1),
        json!({ "op": "mode", "rev": 2, "value": "on", "off_rev": 1 }),
        json!({ "op": "key_revoke", "key": format!("{:016x}", 2) }),
        on("answer", 3, 2),
        on("approach", 4, 1),
    ];
    out.extend((10..150).map(|r| on(if r % 3 == 0 { "discard" } else { "answer" }, r, 1)));
    out
}

#[test]
fn a_consulate_without_bots_keeps_every_byte() {
    let two = ["a", "b"];
    let mut b = Builder::new_with_features(&["a", "b", "c"], 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &two);
    for (id, payload) in (2..).zip(history()) {
        b.commit(ChainChange::Applied { proposal_id: id, surface: Surface::Consulate, payload }, &two);
    }
    verify_chain(&b.blocks).expect("verifies");
    let (mut blocks, mut cuts, mut v2) = (Sha256::new(), Sha256::new(), None);
    for x in &b.blocks {
        blocks.update(signing_bytes(&b.republic_id, x.height, &x.prev, &x.change, v2));
        blocks.update(block_id(&b.republic_id, x, v2));
        blocks.update(serde_json::to_vec(x).expect("json"));
        v2 = block_v2_after(v2, x);
        let st = checkpoint_state(&b.blocks, x.height).expect("folds");
        cuts.update(molt_core::checkpoint_canonical_bytes(&st));
        cuts.update(checkpoint_state_hash(&st));
        cuts.update(serde_json::to_vec(&st).expect("json"));
    }
    let seat = genesis_seat("c", &b, b.blocks.clone());
    let effects: Vec<_> = (2..=156).map(|id| format!("{:?}", seat.consulate_effect(id))).collect();
    let live = serde_json::to_vec(&(&seat.chain.consulate.group, effects)).expect("json");
    let got = [hex::encode(blocks.finalize()), hex::encode(cuts.finalize()), molt_storage::content_hash(&live)];
    assert_eq!(got, PINS);
}
