// SPDX-License-Identifier: GPL-3.0-or-later

//! Only whole numbers enter the chain: a payload must read back from disk
//! to the bytes that were signed.

use super::test_support::*;
use super::*;
use molt_core::{ChainChange, ProposalId, Surface, WorkspaceEvent};
use serde_json::{json, Value};

const PAIR: [&str; 2] = ["petra", "walter"];
const LONG: &str = r#"{"op":"set_name","value":"x","x":0.90494076670778435}"#;

fn parsed(s: &str) -> Value {
    serde_json::from_str(s).expect("json")
}

/// A chain that already holds one still verifies, also after a reopen.
#[test]
fn a_sealed_fraction_survives_the_disk() {
    let mut b = Builder::new(&PAIR, 2);
    b.commit(ChainChange::Applied { proposal_id: 1, surface: Surface::Organization, payload: parsed(LONG) }, &PAIR);
    verify_chain(&b.blocks).expect("verifies as sealed");
    let disk = serde_json::to_string(&b.blocks).expect("write");
    let back: Vec<ChainBlock> = serde_json::from_str(&disk).expect("read");
    verify_chain(&back).expect("verifies after a reopen");
}

#[test]
fn a_fraction_is_refused_when_proposing() {
    let b = Builder::new(&PAIR, 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    for extra in ["0.5", "1e3", "-0.0", "18446744073709551616", r#"[{"deep":[1.0]}]"#] {
        let payload = parsed(&format!(r#"{{"op":"set_name","value":"x","x":{extra}}}"#));
        let e = walter.cmd_propose(Surface::Organization, payload).expect_err(extra);
        assert!(e.to_string().contains("whole numbers only"), "{e}");
    }
    let whole = json!({ "op": "set_name", "value": "x", "a": 0, "b": -7, "c": u64::MAX, "d": i64::MIN });
    walter.cmd_propose(Surface::Organization, whole).expect("whole numbers pass");
}

/// A peer's card with a fraction is dropped, and one an older build left
/// open here is not signed.
#[test]
fn a_fraction_is_refused_from_a_peer_and_never_signed() {
    let b = Builder::new(&PAIR, 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let id = ProposalId(5);
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id, surface: Surface::Organization, payload: parsed(LONG) });
    assert!(!walter.proposals.contains_key(&5));
    assert!(!walter.receive_proposed(5, Surface::Organization, parsed(LONG), "petra"));
    walter.proposals.insert(5, molt_core::ProposalRecord::new(Surface::Organization, parsed(LONG), "petra".to_string()));
    let e = walter.cmd_approve(id, None).expect_err("not signable");
    assert!(e.to_string().contains("whole numbers only"), "{e}");
    assert!(!walter.own_signature_stands(5));
}

/// A block a peer sealed around one is still taken: the verifier's rules
/// did not change.
#[test]
fn a_sealed_fraction_from_a_peer_still_extends() {
    let mut b = Builder::new(&PAIR, 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let block = b.commit(ChainChange::Applied { proposal_id: 1, surface: Surface::Organization, payload: parsed(LONG) }, &PAIR);
    walter.receive_block(block);
    assert_eq!(walter.chain.blocks.len(), 2);
}

/// Exact float parsing leaves every integer's text, and so the signed
/// bytes, as they were.
#[test]
fn integers_read_back_to_the_same_text() {
    let text = r#"{"a":[0,1,-1,1000000],"max":18446744073709551615,"min":-9223372036854775808}"#;
    let v = parsed(text);
    assert_eq!(serde_json::to_string(&v).expect("write"), text);
    assert!(crate::proposals::whole_numbers(&v));
}
