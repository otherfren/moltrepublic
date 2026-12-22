// SPDX-License-Identifier: GPL-3.0-or-later

//! A standing approval re-signs only the change it was given for
//! (`docs_archive/chain/persistent_chain.md` §7.1).

use super::test_support::*;
use super::*;
use molt_core::{EngineStateDump, ProposalId, ProposalState, Surface, WorkspaceEvent};
use serde_json::{json, Value};

const PAIR: [&str; 2] = ["petra", "walter"];
const TRIO: [&str; 3] = ["petra", "walter", "dora"];

fn name(value: &str) -> Value {
    json!({ "op": "set_name", "value": value })
}

fn signed(st: &crate::State, id: u64) -> bool {
    st.own_signature_stands(id)
}

fn grow(st: &mut crate::State, b: &mut Builder, id: u64) {
    b.commit_applied(id, &["petra", "dora"]);
    st.receive_block(b.blocks.last().expect("block").clone());
    assert_eq!(st.chain.blocks.len(), b.blocks.len(), "the head moved");
}

/// Walter at the genesis of a 2-of-3 with card `id` open and approved.
fn approved(b: &Builder, id: u64) -> crate::State {
    let mut walter = genesis_seat("walter", b, b.blocks.clone());
    assert!(walter.receive_proposed(id, Surface::Organization, name("Kept"), "petra"));
    walter.chain_sign_and_gossip_approval(id);
    assert!(signed(&walter, id));
    walter
}

/// A snapshot as a build without the digests wrote it.
fn without_digests(dump: &EngineStateDump) -> EngineStateDump {
    let mut json = serde_json::to_value(dump).expect("json");
    json.as_object_mut().expect("object").remove("own_approval_digests");
    serde_json::from_value(json).expect("an older snapshot loads")
}

/// `st`'s seat reopened from `dump` on `b`'s chain.
fn reopened(b: &Builder, dump: EngineStateDump) -> crate::State {
    let snapshot = molt_core::WorkspaceSnapshot { version: molt_core::STORAGE_VERSION, at_seq: 1, state: dump, chain_height: None };
    let mut back = crate::tests::plain_state();
    back.replay_loaded(Some(snapshot), &[], &b.blocks);
    back.adopt_chain(b.blocks.clone());
    back.reverify_all_pending();
    back.identity_sk = Some(b.key("walter").clone());
    back
}

/// The co-signature of a cut is no approval: a card under the swept cut's
/// id is not signed.
#[test]
fn a_card_under_a_swept_cut_id_is_not_signed() {
    let mut b = Builder::new(&PAIR, 2);
    b.commit_applied(1, &PAIR);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(9, 1, &hash, false);
    assert!(signed(&walter, 9), "the cut is co-signed");
    assert!(walter.dump().own_approvals.is_empty(), "and recorded as nobody's approval");
    b.commit_applied(7, &PAIR);
    walter.receive_block(b.blocks.last().expect("block").clone());
    assert!(walter.receive_proposed(9, Surface::Organization, name("Other"), "petra"));
    b.commit_applied(8, &PAIR);
    walter.receive_block(b.blocks.last().expect("block").clone());
    assert!(!walter.chain.pending_sigs.contains_key(&9), "nobody approved card 9");
}

/// The log keeps the cut's `Approved` frame; its replay approves nothing.
#[test]
fn a_replayed_cut_signature_approves_no_later_card() {
    let mut b = Builder::new(&PAIR, 2);
    b.commit_applied(1, &PAIR);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(9, 1, &hash, false);
    let sig = walter.chain.pending_sigs[&9].sigs[0].sig.clone();
    let env = |seq, by: &str, body| molt_core::EventEnvelope { prev_seq: 0, seq, ts: seq, by: by.to_string(), body };
    let tail = [
        env(2, "walter", WorkspaceEvent::Approved { id: ProposalId(9), by: "walter".into(), height: 2, sig }),
        env(3, "petra", WorkspaceEvent::Proposed { id: ProposalId(9), surface: Surface::Organization, payload: name("Other") }),
    ];
    b.commit_applied(7, &PAIR);
    let mut back = chain_peer("walter", &b, Vec::new());
    back.replay_loaded(None, &tail, &b.blocks);
    back.adopt_chain(b.blocks.clone());
    back.reverify_all_pending();
    back.identity_sk = Some(b.key("walter").clone());
    b.commit_applied(8, &PAIR);
    back.receive_block(b.blocks.last().expect("block").clone());
    assert_eq!(back.proposals[&9].state, ProposalState::Proposed);
    assert!(!signed(&back, 9), "nobody approved card 9");
}

/// An approval of one change never signs another one under its id.
#[test]
fn a_standing_approval_signs_only_its_own_change() {
    let mut b = Builder::new(&TRIO, 2);
    let mut walter = approved(&b, 4);
    grow(&mut walter, &mut b, 100);
    assert!(signed(&walter, 4), "the approved change re-signs");
    walter.proposals.get_mut(&4).expect("card").payload = name("Other");
    grow(&mut walter, &mut b, 101);
    assert!(!signed(&walter, 4), "another change does not");
}

/// Open votes survive a reopen, with or without the digests on disk: the
/// kept signature names the change it was given for.
#[test]
fn an_open_vote_survives_an_older_snapshot() {
    for older in [false, true] {
        let mut b = Builder::new(&TRIO, 2);
        let walter = approved(&b, 4);
        let dump = if older { without_digests(&walter.dump()) } else { walter.dump() };
        let mut back = reopened(&b, dump);
        assert!(signed(&back, 4), "older={older}");
        grow(&mut back, &mut b, 100);
        assert!(signed(&back, 4), "re-signed at the new head, older={older}");
    }
}

/// The same under the `prev`-bound signatures, one block after the vote.
#[test]
fn an_older_snapshot_proves_a_prev_bound_vote() {
    let mut b = Builder::new_with_features(&TRIO, 2, &[molt_core::chain::BLOCK_V2_FEATURE], false);
    b.commit_applied(99, &["petra", "dora"]);
    let walter = approved(&b, 4);
    let dump = without_digests(&walter.dump());
    // the chain on disk may be one block ahead of the snapshot
    b.commit_applied(100, &["petra", "dora"]);
    let mut back = reopened(&b, dump);
    grow(&mut back, &mut b, 101);
    assert!(signed(&back, 4));
}

/// An id an older snapshot lists without a matching signature approves
/// nothing; the member votes again.
#[test]
fn an_unproven_approval_of_an_older_snapshot_is_dropped() {
    let mut b = Builder::new(&TRIO, 2);
    let walter = approved(&b, 4);
    let mut unsigned = without_digests(&walter.dump());
    unsigned.votes.clear();
    let mut other = without_digests(&walter.dump());
    other.proposals.get_mut(&4).expect("card").payload = name("Other");
    for dump in [unsigned, other] {
        let mut chain = b.clone();
        let mut back = reopened(&chain, dump);
        assert!(!signed(&back, 4));
        grow(&mut back, &mut chain, 100);
        assert!(!signed(&back, 4), "nothing is signed for the member");
        back.cmd_approve(ProposalId(4), None).expect("a new vote");
        assert!(signed(&back, 4));
    }
    grow(&mut approved(&b, 4), &mut b, 100);
}
