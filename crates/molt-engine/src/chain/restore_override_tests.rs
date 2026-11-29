// SPDX-License-Identifier: GPL-3.0-or-later

//! Gap 6: an operator lifts its own seat's `seat still active` hold on one
//! restore card (`docs_archive/ritual/recovery_auto_approval.md` §3a).

use super::membership::{CHAIN_DIVERGED, HELD_BY_THE_LOCK, NOT_A_RESTORE_CARD, NOT_HELD_ACTIVE, OVERRIDE_FIRST, OWN_SEAT};
use super::membership_tests::{dora_card_frame, heard};
use super::test_support::*;
use super::*;
use molt_core::{MembershipOp, MoltError, ProposalId, ProposalState, Surface, WorkspaceEvent};

const SEATS: [&str; 3] = ["petra", "walter", "dora"];
/// Minted by petra (sorted [dora, petra, walter]: ids = 2 mod 3).
const CARD: u64 = 8;
const OTHER: u64 = 11;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

/// walter hears dora's old device and holds petra's card `CARD` for dora.
fn walter_holding(b: &Builder) -> crate::State {
    let mut walter = chain_signer("walter", b, b.blocks.clone());
    heard(&mut walter, "dora", 10_000 - 10, 10_000);
    let (frame, _) = dora_card_frame(b, CARD);
    wire(&mut walter, "petra", 1, frame);
    assert!(walter.recovery.held_approvals.contains(&CARD), "held while dora is heard");
    walter
}

fn signed(w: &crate::State, id: u64) -> bool {
    w.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"))
}

fn card(w: &crate::State, id: u64) -> ChainChange {
    w.chain.proposal_changes.get(&id).cloned().expect("open card")
}

fn refusal(r: Result<molt_core::Reply, MoltError>) -> String {
    match r {
        Err(MoltError::Recover(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A second open card for dora (another anchor), as petra sends it.
fn second_card(walter: &mut crate::State, b: &Builder) {
    let npk = "ee".repeat(32);
    let consent = consent_v2_for(b, "dora", &npk, &[], 0, &"cc".repeat(32));
    wire(
        walter,
        "petra",
        2,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(OTHER),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: Some(npk),
            relays: Vec::new(),
            consent: Some(consent),
        },
    );
    assert!(walter.chain.proposal_changes.contains_key(&OTHER));
}

#[test]
fn an_override_lifts_the_hold_on_its_own_card_only() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    second_card(&mut walter, &b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    let (this, other) = (card(&walter, CARD), card(&walter, OTHER));
    assert_eq!(walter.restore_gate_here(CARD, &this, "dora"), None, "lifted on its card");
    assert_eq!(walter.restore_gate_here(OTHER, &other, "dora"), Some(SEAT_STILL_ACTIVE), "never on another");
    assert_eq!(walter.restore_gate_for(CARD, &this, "dora"), Some(SEAT_STILL_ACTIVE), "the lock's gate is unlifted");
    assert!(signed(&walter, CARD), "this seat signs the overridden card");
    assert!(!signed(&walter, OTHER), "and not the other");
    let views = |w: &crate::State, id: u64| {
        let v = w.view(id, w.proposals.get(&id).expect("record"));
        (v.hold, v.hold_overridden)
    };
    assert_eq!(views(&walter, CARD), (None, true));
    assert_eq!(views(&walter, OTHER), (Some(SEAT_STILL_ACTIVE.to_string()), false));
    let heard_secs = |id: u64| walter.view(id, walter.proposals.get(&id).expect("record")).hold_heard_secs;
    assert_eq!((heard_secs(OTHER), heard_secs(CARD)), (Some(10), None), "the age only while held");
}

#[test]
fn an_override_never_lifts_a_diverged_chain() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    heard(&mut walter, "petra", 10_000, 10_000);
    walter.chain.diverged.insert(
        "petra".to_string(),
        molt_core::ChainDivergence { peer: "petra".to_string(), since_height: 0, seen_ts: 1 },
    );
    let change = card(&walter, CARD);
    assert_eq!(walter.restore_gate_here(CARD, &change, "dora"), Some(CHAIN_DIVERGED));
    let v = walter.view(CARD, walter.proposals.get(&CARD).expect("record"));
    assert_eq!((v.hold.as_deref(), v.hold_overridden), (Some(CHAIN_DIVERGED), true));
}

/// F2: behind a peer's head the overridden card is still not signed.
#[test]
fn an_override_never_lifts_catching_up() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    walter.note_peer_height("petra", 40);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert!(!signed(&walter, CARD), "behind: held");
    walter.chain.peer_heights.clear();
    walter.retry_held_restore_approvals();
    assert!(signed(&walter, CARD), "level: signed");
}

/// A v1 consent is the human card: the override lets nothing auto-sign.
#[test]
fn an_override_never_auto_signs_a_v1_consent() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    heard(&mut walter, "dora", 10_000 - 10, 10_000);
    let npk = "dd".repeat(32);
    let v1 = consent_for(&b, "dora", &npk);
    walter.receive_membership_proposal(CARD, MembershipOp::Restored, "dora", &b.pk("dora"), Some(npk), Vec::new(), Some(v1));
    assert!(walter.chain.proposal_changes.contains_key(&CARD), "registered");
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert!(!signed(&walter, CARD), "v1 stays with the human vote");
}

/// Threshold m: consent + one override seal 2-of-3; in 3-of-3 they do not.
#[test]
fn an_override_never_lowers_the_threshold() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert!(signed(&walter, CARD));
    walter.drain_held_seals();
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0, "2 voices of 3: no seal");

    let b = Builder::new(&SEATS, 2);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "consent + walter: 2-of-3 seals");
    verify_chain(&walter.chain.blocks).expect("verifies");
}

#[test]
fn an_override_is_not_honoured_under_the_lock() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    second_card(&mut walter, &b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    walter.lock_force(true);
    walter.chain.lock.enabled_override = Some(true);
    let change = card(&walter, CARD);
    assert_eq!(walter.restore_gate_here(CARD, &change, "dora"), Some(SEAT_STILL_ACTIVE));
    assert_eq!(refusal(walter.cmd_override_restore_hold(ProposalId(OTHER))), HELD_BY_THE_LOCK);
    let v = walter.view(OTHER, walter.proposals.get(&OTHER).expect("record"));
    assert!(v.hold_locked, "the view offers no override under the lock");
    walter.chain.lock.enabled_override = Some(false);
    let v = walter.view(OTHER, walter.proposals.get(&OTHER).expect("record"));
    assert!(!v.hold_locked);
}

#[test]
fn the_override_command_refuses() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    assert!(matches!(walter.cmd_override_restore_hold(ProposalId(999)), Err(MoltError::UnknownProposal(_))));
    let note = propose(&mut walter, Surface::Memory, serde_json::json!({"op": "add_note", "title": "n"}));
    assert_eq!(refusal(walter.cmd_override_restore_hold(ProposalId(note))), NOT_A_RESTORE_CARD);
    heard(&mut walter, "dora", 10_000 - 10, 10_000 + 120);
    assert_eq!(refusal(walter.cmd_override_restore_hold(ProposalId(CARD))), NOT_HELD_ACTIVE);
    assert!(walter.recovery.overrides.is_empty());
    wire(&mut walter, "petra", 2, WorkspaceEvent::Withdrawn { id: ProposalId(CARD), by: "petra".to_string() });
    assert!(matches!(
        walter.cmd_override_restore_hold(ProposalId(CARD)),
        Err(MoltError::AlreadyTerminal(_, ProposalState::Rejected))
    ));

    // the old device never lifts the hold on its own restore
    let mut dora = chain_signer("dora", &b, b.blocks.clone());
    let (frame, _) = dora_card_frame(&b, CARD);
    wire(&mut dora, "petra", 1, frame);
    assert_eq!(refusal(dora.cmd_override_restore_hold(ProposalId(CARD))), OWN_SEAT);
}

/// The override ends with its card: withdrawn, or sealed and then
/// displaced (C.10 reopens it under the same id, unlifted).
#[test]
fn an_override_ends_with_its_card() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    wire(&mut walter, "petra", 2, WorkspaceEvent::Withdrawn { id: ProposalId(CARD), by: "petra".to_string() });
    assert!(walter.recovery.overrides.is_empty(), "gone with the withdrawn card");

    let b = Builder::new(&SEATS, 2);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "sealed");
    assert!(walter.recovery.overrides.is_empty(), "gone with the sealed card");
    let change = walter.chain.blocks[1].change.clone();
    walter.chain.proposal_changes.insert(CARD, change.clone());
    if let Some(p) = walter.proposals.get_mut(&CARD) {
        p.state = ProposalState::Proposed;
    }
    assert!(!walter.restore_overridden(CARD), "a reopened card is not lifted");
}

/// The override lives in memory: a reopen asks the human again.
#[test]
fn an_override_does_not_survive_a_reopen() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    let dump = serde_json::to_string(&walter.dump()).expect("dump");
    assert!(!dump.contains("override"), "nothing of it is persisted");
}

/// No ingest path: every frame petra sends after minting an overridden
/// card leaves walter's own hold standing.
#[test]
fn a_peers_override_never_reaches_this_seat() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut petra = genesis_seat("petra", &b, b.blocks.clone());
    heard(&mut petra, "dora", 10_000 - 10, 10_000);
    let kp_hex = kp_hex_for(&b, "dora");
    let npk = "dd".repeat(32);
    let consent = consent_v2_for(&b, "dora", &npk, &[], 0, &"cc".repeat(32));
    let proof = crate::make_seat_proof(b.key("dora"), "t", &kp_hex, &b.republic_id, &npk, &[]);
    petra.recovery.tickets.insert("t".to_string(), "dora".to_string());
    petra.recovery.override_tickets.insert("t".to_string());
    let id = petra
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, "t", &proof, &npk, &[], &consent, "")
        .expect("the overridden link proposes");
    assert!(petra.restore_overridden(id), "petra lifted its own hold");

    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    heard(&mut walter, "dora", 10_000 - 10, 10_000);
    let frames: Vec<_> = std::mem::take(&mut petra.chain.lock.outbox);
    assert!(!frames.is_empty());
    for env in frames {
        walter.cmd_net_delivered("petra".to_string(), env, None).expect("ack");
    }
    assert!(walter.recovery.overrides.is_empty(), "nothing lifted here");
    assert!(walter.recovery.held_approvals.contains(&id), "walter still holds");
    assert!(!signed(&walter, id));
}

/// The minting operator's override: the link's card inherits it on the
/// coordinator; a link without it still meets the hold.
#[test]
fn a_mint_override_carries_to_its_links_card() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut petra = genesis_seat("petra", &b, b.blocks.clone());
    heard(&mut petra, "dora", 10_000 - 10, 10_000);
    let refused = petra.cmd_recover_invite_start("dora".to_string(), false);
    assert!(matches!(&refused, Err(MoltError::Recover(w)) if w == SEAT_STILL_ACTIVE), "{refused:?}");
    petra.cmd_recover_invite_start("dora".to_string(), true).expect("the override mints");
    assert_eq!(petra.session.notice, "recovery-link-failed:mesh-not-running", "past the hold, no transport here");

    let kp_hex = kp_hex_for(&b, "dora");
    let proof = |t: &str| crate::make_seat_proof(b.key("dora"), t, &kp_hex, &b.republic_id, "", &[]);
    petra.recovery.tickets.insert("plain".to_string(), "dora".to_string());
    let held = petra.verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, "plain", &proof("plain"), "", &[], "", "");
    assert_eq!(held, Err(SEAT_STILL_ACTIVE.to_string()), "a link without the override");
    petra.recovery.tickets.insert("lifted".to_string(), "dora".to_string());
    petra.recovery.override_tickets.insert("lifted".to_string());
    let id = petra
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, "lifted", &proof("lifted"), "", &[], "", "")
        .expect("the overridden link proposes");
    assert!(petra.restore_overridden(id));
    // the override is the seat's, not a carte blanche: a fork still refuses
    heard(&mut petra, "walter", 10_000, 10_000);
    petra.chain.diverged.insert(
        "walter".to_string(),
        molt_core::ChainDivergence { peer: "walter".to_string(), since_height: 0, seen_ts: 1 },
    );
    let refused = petra.cmd_recover_invite_start("dora".to_string(), true);
    assert!(matches!(&refused, Err(MoltError::Recover(w)) if w == CHAIN_DIVERGED), "{refused:?}");
}

/// Effect gate: the block the override let seal is not final, and the
/// override neither adds nor releases a gated effect.
#[test]
fn an_overridden_seal_is_not_final_and_fires_nothing() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 2);
    let mut walter = walter_holding(&b);
    let before = walter.effects_waiting();
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1);
    assert!(!walter.is_final(1), "sealed, not final");
    assert_eq!(walter.effects_waiting(), before);
}

/// C.10 stays its own exemption: a returned restore whose re-key merged
/// here passes without any override.
#[test]
fn a_returned_restore_passes_without_an_override() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 2);
    let mut walter = walter_holding(&b);
    let change = card(&walter, CARD);
    let ChainChange::Membership { nostr_pk, .. } = &change else { panic!("membership") };
    walter.chain.sealed_restores.push_back((CARD, change.clone()));
    let anchor = nostr_pk.clone().expect("anchor");
    walter.recovery.rekeyed_anchors.push_back(("dora".to_string(), anchor));
    assert!(walter.recovery.overrides.is_empty());
    assert_eq!(walter.restore_gate_here(CARD, &change, "dora"), None, "C.10 without an override");
    assert_eq!(walter.sign_blocker(CARD), None, "C.10 re-signs without an override");
}

/// A running seat never mints a link for itself, override or not.
#[test]
fn a_seat_never_mints_its_own_restore() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut petra = genesis_seat("petra", &b, b.blocks.clone());
    for override_hold in [false, true] {
        assert_eq!(refusal(petra.cmd_recover_invite_start("petra".to_string(), override_hold)), OWN_SEAT);
    }
    assert!(petra.recovery.tickets.is_empty() && petra.recovery.override_tickets.is_empty(), "no link to propose from");
}

/// Every path that signs for this seat waits for its own override: a
/// plain approve and a re-signed standing approval alike.
#[test]
fn no_signature_of_this_seat_without_its_override() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    assert_eq!(walter.sign_blocker(CARD).as_deref(), Some(OVERRIDE_FIRST));
    let refused = walter.cmd_approve(ProposalId(CARD), None);
    assert!(matches!(&refused, Err(MoltError::CannotSign(w)) if w == OVERRIDE_FIRST), "{refused:?}");
    assert!(!signed(&walter, CARD));
    walter.chain.own_approvals.insert(CARD);
    walter.resign_standing_approvals();
    assert!(!signed(&walter, CARD), "a standing approval waits too");
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert!(signed(&walter, CARD));
    assert_eq!(walter.sign_blocker(CARD), None);
}

/// The override names the card's content: another change registered
/// under the same id is not lifted.
#[test]
fn an_override_is_bound_to_the_cards_content() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut walter = walter_holding(&b);
    walter.cmd_override_restore_hold(ProposalId(CARD)).expect("override");
    assert!(walter.restore_overridden(CARD));
    let mut other = card(&walter, CARD);
    if let ChainChange::Membership { nostr_pk, .. } = &mut other {
        *nostr_pk = Some("ee".repeat(32));
    }
    walter.chain.proposal_changes.insert(CARD, other.clone());
    assert!(!walter.restore_overridden(CARD), "other content, no override");
    assert_eq!(walter.restore_gate_here(CARD, &other, "dora"), Some(SEAT_STILL_ACTIVE));
}

/// A link's override lives only while its ticket is live, and a
/// withdrawn run's re-armed ticket asks again.
#[test]
fn a_link_override_needs_a_live_ticket_and_dies_with_a_withdrawal() {
    let _rt = rt();
    let _g = _rt.enter();
    let b = Builder::new(&SEATS, 3);
    let mut petra = genesis_seat("petra", &b, b.blocks.clone());
    heard(&mut petra, "dora", 10_000 - 10, 10_000);
    let kp_hex = kp_hex_for(&b, "dora");
    let npk = "dd".repeat(32);
    let consent = consent_v2_for(&b, "dora", &npk, &[], 0, &"cc".repeat(32));
    let proof = crate::make_seat_proof(b.key("dora"), "t", &kp_hex, &b.republic_id, &npk, &[]);
    let request = |p: &mut crate::State| {
        p.verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, "t", &proof, &npk, &[], &consent, "")
    };
    petra.recovery.override_tickets.insert("t".to_string());
    assert_eq!(request(&mut petra), Err(SEAT_STILL_ACTIVE.to_string()), "a spent or unknown ticket carries nothing");
    petra.recovery.tickets.insert("t".to_string(), "dora".to_string());
    let id = request(&mut petra).expect("the live overridden ticket proposes");
    petra.recovery.tickets.remove("t");
    petra.recovery.spent_tickets.insert("t".to_string());
    let attempt = molt_net::invite::recover_attempt_id(&kp_hex);
    assert!(petra.withdraw_restore("dora", &attempt, &npk), "withdrawn");
    assert!(petra.recovery.tickets.contains_key("t"), "the ticket is live again");
    assert!(!petra.recovery.override_tickets.contains("t"), "a re-run needs a new decision");
    assert!(!petra.restore_overridden(id));
}
