// SPDX-License-Identifier: GPL-3.0-or-later

//! A displaced block is this seat's approval only where its own signature
//! verifies (`docs_archive/chain/persistent_chain.md` §7.1).

use super::test_support::*;
use super::*;
use molt_core::{ChainChange, MembershipOp, ProposalId, ProposalState, RosterAttestation, Surface, WorkspaceEvent};
use serde_json::json;

const SEATS: [&str; 3] = ["a", "b", "c"];

fn note(id: u64) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": id }) }
}

fn id_of(b: &Builder, block: &ChainBlock) -> String {
    block_id(&b.republic_id, block, b.v2_from)
}

fn lower_rival(b: &Builder, than: &ChainBlock) -> ChainBlock {
    (0..400u64)
        .map(|i| b.seal(than.height, note(800 + i), &["a", "c"]))
        .find(|r| id_of(b, r) < id_of(b, than))
        .expect("a lower rival")
}

fn junk(member: &str) -> RosterAttestation {
    RosterAttestation { member: member.into(), sig: "00".repeat(64) }
}

fn propose(st: &mut crate::State, seq: u64, change: &ChainChange) {
    let ChainChange::Applied { proposal_id, surface, payload } = change.clone() else { panic!("card") };
    wire(st, "c", seq, WorkspaceEvent::Proposed { id: ProposalId(proposal_id), surface, payload });
}

/// b's card 700 sealed as `sealed`, then displaced: whether b signs again.
fn signs_after_displacement(b: &Builder, card: &ChainChange, sealed: ChainBlock) -> bool {
    let rival = lower_rival(b, &sealed);
    let mut bs = genesis_seat("b", b, b.blocks.clone());
    propose(&mut bs, 10, card);
    wire(&mut bs, "c", 11, WorkspaceEvent::Committed(sealed));
    wire(&mut bs, "c", 12, WorkspaceEvent::Committed(rival.clone()));
    assert_eq!(bs.chain.head.as_ref().map(|h| h.hash.clone()), Some(id_of(b, &rival)), "displaced");
    assert_eq!(bs.proposals[&700].state, ProposalState::Proposed);
    bs.own_signature_stands(700)
}

#[test]
fn only_a_verified_own_signature_returns_as_a_vote() {
    for features in [&[][..], &[molt_core::chain::BLOCK_V2_FEATURE][..]] {
        let b = Builder::new_with_features(&SEATS, 2, features, false);
        let mine = b.seal(1, note(700), &["a", "b"]);
        assert!(signs_after_displacement(&b, &note(700), mine), "a real vote stands");
        let mut claimed = b.seal(1, note(700), &["a", "c"]);
        claimed.sigs.push(junk("b"));
        assert!(!signs_after_displacement(&b, &note(700), claimed), "a claimed one does not");
    }
}

/// The signed block names the card's id but another change: the open card
/// was never approved.
#[test]
fn a_vote_returns_only_to_the_change_it_sealed() {
    let b = Builder::new(&SEATS, 2);
    let other = ChainChange::Applied { proposal_id: 700, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": 1 }) };
    let sealed = b.seal(1, other, &["a", "b"]);
    assert!(!signs_after_displacement(&b, &note(700), sealed));
}

/// The same for a restore: the reopened card re-signs only where this
/// seat's signature on the block verifies.
#[test]
fn a_displaced_restore_returns_only_a_verified_vote() {
    for real in [true, false] {
        let b = Builder::new(&SEATS, 2);
        let restore = ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "c".to_string(),
            identity_pk: b.pk("c"),
            nostr_pk: Some("dd".repeat(32)),
            relays: Vec::new(),
            consent: None,
        };
        // b's own signature or a claimed one; c's fills the threshold
        let mut sealed = b.seal(1, restore, if real { &["a", "b"] } else { &["a", "c"] });
        if !real {
            sealed.sigs.push(junk("b"));
        }
        let rival = lower_rival(&b, &sealed);
        let mut bs = genesis_seat("b", &b, b.blocks.clone());
        bs.chain.sealed_restores.push_back((700, sealed.change.clone()));
        let card = json!({ "op": "restore_member", "member": "c" });
        let mut record = molt_core::ProposalRecord::new(Surface::Organization, card, "a".to_string());
        record.state = ProposalState::Applied;
        bs.proposals.insert(700, record);
        wire(&mut bs, "a", 11, WorkspaceEvent::Committed(sealed));
        wire(&mut bs, "a", 12, WorkspaceEvent::Committed(rival));
        assert_eq!(bs.proposals[&700].state, ProposalState::Proposed, "displaced");
        assert_eq!(bs.dump().own_approvals.contains(&700), real, "real={real}");
    }
}
