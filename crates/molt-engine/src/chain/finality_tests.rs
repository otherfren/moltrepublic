// SPDX-License-Identifier: GPL-3.0-or-later

//! G1: the final height `F` (`docs/chain/effect_gate_plan.md` §2, §7).

use super::*;
use crate::chain::test_support::*;
use molt_core::{HeightHash, Surface, WorkspaceEvent};
use molt_storage::identity_sign;
use serde_json::json;

const SEATS: [&str; 3] = ["petra", "walter", "dora"];

/// A 2-of-3 chain of genesis + three applied blocks, held by walter.
fn walter_at_three() -> (crate::State, Builder) {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let walter = chain_peer_3("walter", &b);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);
    (walter, b)
}

/// A catch-up request whose top sample is the block at `height` of `b`.
fn report(b: &Builder, height: u64) -> WorkspaceEvent {
    let block = b.blocks.iter().find(|x| x.height == height).expect("a block");
    WorkspaceEvent::ChainRequest {
        from_height: height + 1,
        known: vec![HeightHash { height, hash: block_hash(&b.republic_id, block) }],
    }
}

fn waits(st: &crate::State) -> Vec<String> {
    st.final_wait()
}

#[test]
fn f_is_the_anchor_when_no_seat_has_reported() {
    let (walter, _) = walter_at_three();
    assert_eq!(walter.final_height(), 0, "the genesis is the anchor");
    assert_eq!(waits(&walter), vec!["dora", "petra"]);
    assert!(walter.is_final(0));
    assert!(!walter.is_final(1));
}

/// After a cut the anchor is the cut block; a report of a pruned block
/// is no evidence and never pulls F below it.
#[test]
fn f_is_the_cut_after_a_checkpoint() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint { upto: 1, state_hash: hash };
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 2, &change));
    walter.receive_approval(40, "petra", 2, &sig);
    let payload = json!({"op": "add_note", "title": "after the cut"});
    walter.receive_proposed(41, Surface::Memory, payload.clone(), "peer");
    let post = ChainChange::Applied { proposal_id: 41, surface: Surface::Memory, payload };
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 3, &post));
    walter.receive_approval(41, "petra", 3, &sig);
    walter.chain_sign_and_gossip_approval(41);
    assert_eq!(walter.chain.blocks.first().expect("anchor").height, 2, "the cut is the anchor");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);

    assert_eq!(walter.final_height(), 2);
    assert_eq!(waits(&walter), vec!["petra"]);
    wire(&mut walter, "petra", 1, report(&b, 1));
    assert_eq!(walter.final_height(), 2, "a pruned block proves nothing");
}

#[test]
fn f_rises_to_the_lowest_reported_on_branch_height() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 0, "dora has not reported");
    assert_eq!(waits(&walter), vec!["dora"]);
    wire(&mut walter, "dora", 1, report(&b, 2));
    assert_eq!(walter.final_height(), 2, "the lowest report");
    assert_eq!(waits(&walter), vec!["dora"]);
    assert!(walter.is_final(2));
    assert!(!walter.is_final(3));
    wire(&mut walter, "dora", 2, report(&b, 3));
    assert_eq!(walter.final_height(), 3, "everyone at my head");
    assert!(waits(&walter).is_empty());
}

/// My own head bounds F: a peer ahead of me finalizes nothing I lack.
#[test]
fn my_own_head_is_counted() {
    let (mut walter, mut b) = walter_at_three();
    b.commit_applied(4, &["petra", "dora"]);
    wire(&mut walter, "petra", 1, report(&b, 4));
    wire(&mut walter, "dora", 1, report(&b, 4));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3, "walter lags");
    assert_eq!(walter.final_height(), 0, "a block walter lacks is no report");
    wire(&mut walter, "petra", 2, report(&b, 3));
    wire(&mut walter, "dora", 2, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
}

#[test]
fn a_seat_on_another_branch_holds_f_at_the_anchor() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    let foreign = WorkspaceEvent::ChainRequest {
        from_height: 4,
        known: vec![HeightHash { height: 3, hash: "ab".repeat(32) }],
    };
    wire(&mut walter, "dora", 1, foreign);
    assert_eq!(walter.final_height(), 0, "a foreign head is no report");
    assert_eq!(waits(&walter), vec!["dora"]);

    // an on-branch report, then a newer block of another branch
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    let other = b.seal_on(4, &"cd".repeat(32), applied(9, json!({"op": "add_note", "title": "other"})), &["petra", "dora"]);
    wire(&mut walter, "dora", 2, WorkspaceEvent::Committed(other));
    assert!(walter.chain.diverged.contains_key("dora"));
    assert_eq!(walter.final_height(), 0, "a diverged seat holds F at the anchor");
    assert_eq!(waits(&walter), vec!["dora"]);
}

#[test]
fn a_restored_seats_new_incarnation_holds_f_until_its_first_frame() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 5, report(&b, 3));
    wire(&mut walter, "dora", 5, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    walter.reset_peer_accept_window(&"dora".to_string());
    assert_eq!(walter.final_height(), 0, "the old device's report is gone");
    assert_eq!(waits(&walter), vec!["dora"]);
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3, "the new device's first frame counts");
}

/// Reports live in memory only; a reopen starts F at the anchor.
#[test]
fn a_reopen_starts_f_at_the_anchor() {
    let mut b = Builder::new(&SEATS, 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &SEATS);
    wire(&mut walter, "petra", 1, report(&b, 3));
    wire(&mut walter, "dora", 1, report(&b, 3));
    assert_eq!(walter.final_height(), 3);
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", true);
    assert_eq!(back.chain.head.as_ref().expect("head").height, 3);
    assert_eq!(back.final_height(), 0);
    assert_eq!(waits(&back), vec!["dora", "petra"]);
}

#[test]
fn status_carries_f_and_its_wait() {
    let (mut walter, b) = walter_at_three();
    wire(&mut walter, "petra", 1, report(&b, 2));
    let sync = walter.chain_sync();
    assert_eq!(sync.final_height, 0);
    assert_eq!(sync.final_wait, vec!["dora"]);
    wire(&mut walter, "dora", 1, report(&b, 3));
    let sync = walter.chain_sync();
    assert_eq!(sync.final_height, 2);
    assert_eq!(sync.final_wait, vec!["petra"]);
}

#[test]
fn the_height_of_an_applied_change() {
    let (walter, _) = walter_at_three();
    let of = |id: u64| {
        walter.block_height_where(|c| matches!(c, ChainChange::Applied { proposal_id, .. } if *proposal_id == id))
    };
    assert_eq!(of(2), Some(2));
    assert_eq!(of(9), None);
}
