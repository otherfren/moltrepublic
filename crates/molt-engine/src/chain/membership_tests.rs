// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests for [`super::membership`]: the recovery re-admission, its
//! consent-verified auto-approval and the coordinator's re-key.

use super::test_support::*;
use super::*;
use super::membership::nostr_rekey;
use molt_core::{ChainChange, MembershipOp, Surface};
use molt_storage::SigningKey;
use serde_json::json;

/// **A wire membership proposal passes its gates BEFORE it is recorded.**
/// Recording first persisted a phantom card per frame and let one
/// `id = u64::MAX - 1` set `next_id = u64::MAX` on every node — after
/// which every further proposal in the republic silently vanished
/// (review 2026-08-25, HIGH).
#[test]
fn a_membership_proposal_with_an_implausible_id_is_not_recorded() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let next_before = walter.next_id;
    let hostile = u64::MAX - 1;
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(hostile),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: None,
        },
    );
    assert_eq!(walter.next_id, next_before, "next_id is not poisoned");
    assert!(!walter.proposals.contains_key(&hostile), "no phantom card");
    assert!(!walter.chain.proposal_changes.contains_key(&hostile), "nothing registered");
}

/// An applied MEMBERSHIP card reads its voters from the sealed block
/// too — matched by content (op + member), since a Membership block
/// carries no proposal id (review 2026-08-09, finding 7).
#[test]
fn an_applied_membership_card_reports_the_block_signers() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let block = b.seal(
        1,
        ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b
                .keys
                .iter()
                .find(|(m, _)| m == "dora")
                .map(|(_, sk)| hex::encode(sk.verifying_key().to_bytes()))
                .expect("dora's key"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: None,
        },
        &["petra", "walter"],
    );
    b.push(block);
    let mut peer = chain_peer_3("walter", &b);
    assert_eq!(
        peer.chain.head.as_ref().map(|h| h.height),
        Some(1),
        "the membership block adopted"
    );
    peer.proposals.insert(
        4,
        molt_core::ProposalRecord { state: ProposalState::Applied, ..molt_core::ProposalRecord::new(Surface::Organization, json!({ "op": "restore_member", "member": "dora" }), String::new()) },
    );
    let p = peer.proposals.get(&4).cloned().expect("card");
    let v = peer.view(4, &p);
    assert_eq!(v.approvals, 2, "the membership block's signature count");
}

/// SECURITY (total-review 2026-07-18): a peer-chosen id must never let
/// a MEMBERSHIP proposal hijack a surface proposal's approvals — the
/// same forge the checkpoint arm was hardened against, on the older
/// membership arm. And symmetrically a surface proposal must not shadow
/// a pending chain change.
#[test]
fn a_membership_proposal_cannot_hijack_a_colliding_surface_id() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    // honest surface proposal id 5, awaiting approvals
    walter.receive_proposed(5, Surface::Memory, json!({"op": "add_note"}), "peer");
    // attacker gossips a membership change under the SAME id
    walter.receive_membership_proposal(5, MembershipOp::Joined, "mallory", &"ab".repeat(32), None, Vec::new(), None);
    // the id still resolves to the SURFACE proposal — approving it can
    // never sign membership bytes
    assert!(matches!(
        walter.proposal_change(5),
        Some(ChainChange::Applied { .. })
    ));
    // the reverse: a surface proposal cannot shadow a pending membership
    let mut walter2 = chain_signer("walter", &b, b.blocks.clone());
    walter2.receive_membership_proposal(6, MembershipOp::Restored, "petra", &b.pk("petra"), None, Vec::new(), None);
    walter2.receive_proposed(6, Surface::Memory, json!({"op": "add_note"}), "peer");
    assert!(matches!(
        walter2.proposal_change(6),
        Some(ChainChange::Membership { .. })
    ));
    assert!(!walter2.proposals.contains_key(&6), "surface proposal refused");
}

/// Recovery step ❸: a coordinator re-admits a returning member ONLY on a
/// valid seat proof against the anchored identity — a forged proof, or a
/// request that would re-key to a different identity, is refused. A pass
/// proposes the threshold Restored block.
#[test]
fn a_coordinator_re_admits_only_a_valid_seat_proof() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let ticket = "recovery-ticket-xyz";
    let kp_hex = &kp_hex_for(&b, "dora");

    // the returning member (dora) signs the seat proof with its OWN key
    let good = crate::make_seat_proof(b.key("dora"), ticket, kp_hex, &rid, "", &[]);
    let id = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, ticket, &good, "", &[], "", "")
        .expect("a valid seat proof re-admits");
    assert!(matches!(
        coord.chain.proposal_changes.get(&id),
        Some(ChainChange::Membership {
            op: MembershipOp::Restored,
            ..
        })
    ));
    // a verified request registers the pending recovery (the MLS re-key
    // consumes it the moment the block commits — even synchronously)
    assert!(coord.recovery.pending.contains_key("dora"));

    // a proof signed by the WRONG key (petra forging dora's) is rejected
    let forged = crate::make_seat_proof(b.key("petra"), ticket, kp_hex, &rid, "", &[]);
    assert!(coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, ticket, &forged, "", &[], "", "")
        .is_err());

    // a request that re-keys the seat to a DIFFERENT identity is rejected —
    // recovery re-derives the SAME key
    assert!(coord
        .verify_and_propose_restore("dora", &b.pk("walter"), kp_hex, ticket, &good, "", &[], "", "")
        .is_err());
}

/// The rejoiner's consent counts as ONE distinct signer (recovery
/// approval design, 2026-08-08): at m = n the coordinator's single
/// surviving signature plus a valid consent seals the Restored block —
/// the case that was a structural dead end before — and the sealed
/// chain verifies from zero on an adopting reader.
#[test]
fn a_consented_restore_seals_at_m_equals_n() {
    let b = Builder::new(&["petra", "walter"], 2);
    let walter_pk = b.pk("walter");
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let consent = consent_for(&b, "walter", "");
    petra.propose_membership(
        MembershipOp::Restored,
        "walter",
        &walter_pk,
        None,
        Vec::new(),
        Some(consent),
    );
    let head = petra.chain.head.as_ref().expect("head");
    assert_eq!(head.height, 1, "petra's signature + walter's consent reach 2-of-2");
    verify_chain(&petra.chain.blocks).expect("an adopting reader accepts the consented block");
}

/// The approval surface (recovery approval design, 2026-08-08): a
/// verified request creates a HUMAN-visible proposal record, a survivor
/// approves it through the PUBLIC `cmd_approve`, and the commit settles
/// the record to `Applied` with the vote bookkeeping dropped.
#[test]
fn a_wire_membership_proposal_is_votable_without_hand_applying() {
    // D3: the applier runs only for the proposer's OWN log, so the wire
    // arm must create the human-facing record itself — without it a
    // receiver held no card, cmd_approve said UnknownProposal, and an
    // m>=3 recovery stalled (coordinator co-sign + rejoiner consent are
    // only 2 distinct signers).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let consent = consent_for(&b, "dora", "");
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(5),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: Some(consent),
        },
    );
    assert!(
        walter.proposals.contains_key(&5),
        "the receiver holds the votable card"
    );
    walter.cmd_approve(ProposalId(5), None).expect("the survivor can approve");
}

#[test]
fn a_membership_proposal_is_a_visible_approvable_record() {
    // CONSENT-LESS (a legacy rejoiner): the one restore shape that still
    // needs the human vote — auto-approval only ever signs a consent this
    // node verified itself (recovery_auto_approval.md §2).
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let ticket = "recovery-ticket-xyz";
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), ticket, kp_hex, &rid, "", &[]);
    let id = coord
        .verify_and_propose_restore(
            "dora",
            &b.pk("dora"),
            kp_hex,
            ticket,
            &proof,
            "",
            &[],
            "",
            "",
        )
        .expect("a valid request proposes");

    // visible on the proposer: a real record with the reserved op
    let rec = coord.proposals.get(&id).expect("the proposer holds a record");
    assert_eq!(rec.payload["op"], "restore_member");
    assert_eq!(rec.payload["member"], "dora");
    assert_eq!(rec.state, ProposalState::Proposed, "1 of 2 voices - still open");

    // …and on a receiver: the gossip's log event creates the SAME record
    let env = walter.make_env(
        "petra".to_string(),
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(id),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: None,
        },
    );
    walter.apply(&env);
    walter.receive_membership_proposal(
        id,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        None,
        Vec::new(),
        None,
    );
    assert_eq!(
        walter.proposals.get(&id).map(|p| p.state),
        Some(ProposalState::Proposed),
        "the receiver sees an open, votable record"
    );
    assert!(
        !walter
            .chain.pending_sigs
            .get(&id)
            .is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "a consent-less restore never auto-signs - the human vote is the content"
    );
    let petra_sig = coord
        .chain.pending_sigs
        .get(&id)
        .expect("petra's pending set")
        .sigs
        .iter()
        .find(|a| a.member == "petra")
        .expect("petra co-signed")
        .sig
        .clone();
    walter.receive_approval(id, "petra", 1, &petra_sig);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        0,
        "1 signature + no consent stays open"
    );

    // the PUBLIC approve — the exact call that answered UnknownProposal
    // before the record existed
    walter.cmd_approve(ProposalId(id), None).expect("approve accepts the id");

    // petra + walter = 2-of-3: sealed, settled
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1);
    assert_eq!(
        walter.proposals.get(&id).map(|p| p.state),
        Some(ProposalState::Applied),
        "the commit settles the record"
    );
    assert!(
        !walter.chain.pending_sigs.contains_key(&id) && !walter.chain.proposal_changes.contains_key(&id),
        "the vote bookkeeping is dropped"
    );
    verify_chain(&walter.chain.blocks).expect("the sealed chain verifies from zero");
}

/// Auto-approval (recovery_auto_approval.md §3): a survivor that RECEIVES
/// a `Restored` proposal carrying a consent it can verify itself signs it
/// without a human — the recovery completes as soon as m survivors are
/// online, no card-clicking required. The seal needs no `cmd_approve`.
#[test]
fn a_consented_restore_is_approved_without_a_human() {
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 3);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let ticket = "recovery-ticket-xyz";
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), ticket, kp_hex, &rid, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let id = coord
        .verify_and_propose_restore(
            "dora",
            &b.pk("dora"),
            kp_hex,
            ticket,
            &proof,
            "",
            &[],
            &consent,
            "",
        )
        .expect("a valid request proposes");

    let env = walter.make_env(
        "petra".to_string(),
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(id),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: Some(consent.clone()),
        },
    );
    walter.apply(&env);
    walter.receive_membership_proposal(
        id,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        None,
        Vec::new(),
        Some(consent),
    );
    // the receipt alone put walter's REAL signature into the pending set
    assert!(
        walter
            .chain.pending_sigs
            .get(&id)
            .is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "a verified consent auto-signs on receipt"
    );
    // …and petra's gossiped signature completes the threshold: petra +
    // walter + dora's consent = 3-of-4, sealed with no cmd_approve call
    let petra_sig = coord
        .chain.pending_sigs
        .get(&id)
        .expect("petra's pending set")
        .sigs
        .iter()
        .find(|a| a.member == "petra")
        .expect("petra co-signed")
        .sig
        .clone();
    walter.receive_approval(id, "petra", 1, &petra_sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1);
    assert_eq!(
        walter.proposals.get(&id).map(|p| p.state),
        Some(ProposalState::Applied),
        "the commit settles the record without a human approve"
    );
    verify_chain(&walter.chain.blocks).expect("the sealed chain verifies from zero");
}

/// A v1 consent binds neither relays nor position (audit 2026-10-10 #5,
/// #6): it still registers and still counts as a voice, but no survivor
/// signs it unattended (`recovery_auto_approval.md` §7e).
#[test]
fn a_v1_consent_is_left_to_the_human_vote() {
    let b = Builder::new(&["petra", "walter", "dora"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.receive_membership_proposal(
        7,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some("dd".repeat(32)),
        vec!["wss://any".to_string()],
        Some(consent_for(&b, "dora", &"dd".repeat(32))),
    );
    assert!(walter.chain.proposal_changes.contains_key(&7), "the card registers");
    assert!(
        !walter.chain.pending_sigs.get(&7).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "a v1 consent never auto-signs"
    );
}

/// 2-of-3 on petra, walter, dora; the `set_features` vote at 2 enables
/// the rank, so H = 3.
fn ranked() -> Builder {
    let mut b = Builder::new_with_features(&ROSTER, 2, &[molt_core::chain::BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_org(2, "set_features", molt_core::chain::RANK_FEATURE, &["petra", "walter"]);
    b
}

/// A v1 restore of dora at `height`, signed by petra, linked to `b`'s head.
fn v1_restore_block(b: &Builder, height: u64) -> ChainBlock {
    let npk = "dd".repeat(32);
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(npk.clone()),
        relays: Vec::new(),
        consent: Some(consent_for(b, "dora", &npk)),
    };
    b.seal(height, change, &["petra"])
}

/// Gap 18: the local cutoff is `rank_from`, H = e + 1, to the height.
#[test]
fn the_local_v1_cutoff_is_the_rank_height() {
    let b = ranked();
    let walter = genesis_seat("walter", &b, b.blocks.clone());
    assert_eq!(walter.rank_from(), Some(3));
    let change = v1_restore_block(&b, 3).change;
    assert_eq!(walter.restore_consent_at(&change, 2), Ok(crate::chain::ConsentKind::V1));
    assert_eq!(walter.restore_consent_at(&change, 3), Err("consent is v1"));
}

/// Gap 18: a run of another branch is judged by the same H; an enabling
/// block above the fork point is not the run's.
#[test]
fn a_branch_run_refuses_a_v1_consent_from_the_rank_height() {
    let b = ranked();
    let walter = genesis_seat("walter", &b, b.blocks.clone());
    let err = walter.verify_run(&[v1_restore_block(&b, 3)]).expect_err("above H");
    assert!(err.contains("consent is v1"), "{err}");
    let mut fork = b.clone();
    fork.blocks.truncate(2);
    fork.head_hash = block_id(&b.republic_id, &b.blocks[1], b.v2_from);
    walter.verify_run(&[v1_restore_block(&fork, 2)]).expect("below the enabling block");
}

/// Gap 18: a run that carries the enabling block itself refuses the v1
/// consent after it.
#[test]
fn a_branch_run_with_its_own_enabling_block_refuses_a_v1_consent() {
    let b = ranked();
    let walter = genesis_seat("walter", &b, b.blocks[..2].to_vec());
    assert_eq!(walter.rank_from(), None);
    let err = walter
        .verify_run(&[b.blocks[2].clone(), v1_restore_block(&b, 3)])
        .expect_err("the run enables the rank");
    assert!(err.contains("consent is v1"), "{err}");
}

/// Dora's v1 restore request on `coord`, proposed or refused.
fn propose_v1(coord: &mut crate::State, b: &Builder) -> Result<u64, String> {
    let rid = b.republic_id.clone();
    let kp_hex = &kp_hex_for(b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &rid, "", &[]);
    let consent = consent_for(b, "dora", "");
    coord.verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], &consent, "")
}

/// Gap 18 review: a v1 link minted before H and used after it is refused
/// with the remedy.
#[test]
fn a_v1_request_after_h_is_refused_with_the_remedy() {
    let b = ranked();
    let mut petra = genesis_seat("petra", &b, b.blocks.clone());
    let err = propose_v1(&mut petra, &b).expect_err("above H");
    assert_eq!(err, "restore consent is v1 for dora - mint a new one");
}

/// Gap 18 review: the coordinator whose v1 card is dropped at H refuses
/// the returner, so its ritual ends with a reason.
#[test]
fn a_v1_card_dropped_at_h_refuses_the_returner() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = ranked();
    let mut petra = genesis_seat("petra", &b, b.blocks[..2].to_vec());
    propose_v1(&mut petra, &b).expect("below H it proposes");
    assert!(petra.recovery.pending.contains_key("dora"));
    let enabling = b.blocks[2].clone();
    assert!(petra.append_committed_block(enabling.clone()));
    petra.after_block_applied(&enabling);
    assert!(!petra.recovery.pending.contains_key("dora"), "set aside with its card");
    assert_eq!(petra.session.notice, "recover-refused:dora:restore consent is v1 - mint a new one");
}

/// Gap 18 (Q8): from the rank activation a v1 card never registers, so
/// nobody signs or seals it.
#[test]
fn a_v1_consent_is_refused_once_the_rank_is_active() {
    let b = ranked();
    let mut walter = genesis_seat("walter", &b, b.blocks.clone());
    assert_eq!(walter.rank_from(), Some(3));
    walter.receive_membership_proposal(
        7,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some("dd".repeat(32)),
        Vec::new(),
        Some(consent_for(&b, "dora", &"dd".repeat(32))),
    );
    assert!(!walter.chain.proposal_changes.contains_key(&7), "a v1 card is refused");
}

/// Gap 18: a v1 card registered below H is dropped once the enabling block makes
/// the rank active - it could never seal.
#[test]
fn a_v1_card_is_dropped_when_the_rank_turns_active() {
    let b = ranked();
    let mut walter = genesis_seat("walter", &b, b.blocks[..2].to_vec());
    assert_eq!(walter.rank_from(), None);
    walter.receive_membership_proposal(
        7,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some("dd".repeat(32)),
        Vec::new(),
        Some(consent_for(&b, "dora", &"dd".repeat(32))),
    );
    assert!(walter.chain.proposal_changes.contains_key(&7), "below H it registers");
    wire(&mut walter, "petra", 40, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert_eq!(walter.rank_from(), Some(3));
    assert!(!walter.chain.proposal_changes.contains_key(&7), "the sweep drops it");
}

/// Gap 18: on a rank chain every seat runs a v2 build, so the mint is v2
/// whatever this node heard announced.
#[test]
fn a_rank_chain_mints_a_v2_consent_without_announcements() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = ranked();
    let (petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    assert_eq!(petra.rank_from(), Some(3));
    assert!(matches!(minted_consent_kind(&petra, &b), crate::chain::ConsentKind::V2 { .. }));
}

/// Audit #5: a survivor signs only the relays the rejoiner declared.
#[test]
fn a_v2_consent_beside_swapped_relays_never_auto_signs() {
    let b = Builder::new(&["petra", "walter", "dora"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let npk = "dd".repeat(32);
    let signed = vec!["wss://a".to_string()];
    let consent = consent_v2_for(&b, "dora", &npk, &signed, 0, &"cc".repeat(32));
    walter.receive_membership_proposal(
        7,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some(npk.clone()),
        vec!["wss://evil".to_string()],
        Some(consent.clone()),
    );
    assert!(!walter.chain.proposal_changes.contains_key(&7), "an unsealable card is refused");
    assert!(!walter.chain.pending_sigs.get(&7).is_some_and(|p| !p.sigs.is_empty()));
    // the honest relays sign
    walter.receive_membership_proposal(
        8,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some(npk),
        signed,
        Some(consent),
    );
    assert!(
        walter.chain.pending_sigs.get(&8).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "the declared relays auto-sign"
    );
}

/// Audit #6 at the coordinator: a sealed v2 consent never proposes again,
/// and one minted for a far-off height is stale.
#[test]
fn a_spent_or_stale_v2_consent_is_refused_at_the_coordinator() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let kp_hex = &kp_hex_for(&b, "dora");
    let npk = "dd".repeat(32);
    let relays = vec!["wss://a".to_string()];
    let propose = |coord: &mut crate::State, ticket: &str, consent: &str| {
        let proof = crate::make_seat_proof(b.key("dora"), ticket, kp_hex, &rid, &npk, &relays);
        coord.verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, ticket, &proof, &npk, &relays, consent, "")
    };
    let stale = consent_v2_for(&b, "dora", &npk, &relays, 5, &"cc".repeat(32));
    let err = propose(&mut coord, "t0", &stale).expect_err("an anchor above the head is refused");
    assert!(err.contains("stale"), "{err}");

    let consent = consent_v2_for(&b, "dora", &npk, &relays, 0, &"cc".repeat(32));
    propose(&mut coord, "t1", &consent).expect("a fresh consent proposes");
    assert_eq!(coord.chain.head.as_ref().expect("head").height, 1, "petra + consent seal at m = 2");
    let ChainChange::Membership { relays: carried, .. } = &coord.chain.blocks[1].change else {
        panic!("a membership block");
    };
    assert_eq!(carried, &relays, "the block carries the signed declaration");
    let err = propose(&mut coord, "t2", &consent).expect_err("the replay is refused");
    assert!(err.contains("spent"), "{err}");
    verify_chain(&coord.chain.blocks).expect("the sealed chain verifies");
}

/// A v1 consent at the coordinator gets the human card too (§7e): no
/// self-cosign, so on m = 2 it does not seal with the consent alone.
#[test]
fn a_v1_consent_is_not_cosigned_by_the_coordinator() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &rid, "", &[]);
    let consent = consent_for(&b, "dora", "");
    let id = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], &consent, "")
        .expect("a v1 request still proposes");
    assert_eq!(coord.chain.head.as_ref().expect("head").height, 0, "nothing sealed");
    assert!(
        !coord.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "petra")),
        "the coordinator does not sign a v1 consent unattended"
    );
}

fn register_v2(st: &mut crate::State, b: &Builder, id: u64, npk: &str, anchor_height: u64) {
    let consent = consent_v2_for(b, "dora", npk, &[], anchor_height, &"cc".repeat(32));
    st.receive_membership_proposal(
        id,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some(npk.to_string()),
        Vec::new(),
        Some(consent),
    );
}

/// A registered v2 card that can no longer seal (spent by a sibling
/// restore) leaves the registry, so it never pins the seat's pending cap.
#[test]
fn a_spent_v2_card_is_swept_from_the_registry() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora", "erika"], 4);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    for (i, id) in [7u64, 8, 9].into_iter().enumerate() {
        register_v2(&mut walter, &b, id, &format!("d{i}").repeat(32), 0);
    }
    assert_eq!(walter.chain.proposal_changes.len(), 3, "three cards register");
    let block = b.commit(
        ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: Some("ee".repeat(32)),
            relays: Vec::new(),
            consent: None,
        },
        &["petra", "walter", "erika", "dora"],
    );
    assert!(walter.append_committed_block(block.clone()), "the sibling restore applies");
    walter.after_block_applied(&block);
    assert!(walter.chain.proposal_changes.is_empty(), "spent cards are swept");
    // the cap is free again for a consent over the new anchor
    let consent = consent_v2_for(&b, "dora", &"ff".repeat(32), &[], 1, &"ee".repeat(32));
    walter.receive_membership_proposal(
        10,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some("ff".repeat(32)),
        Vec::new(),
        Some(consent),
    );
    assert!(walter.chain.proposal_changes.contains_key(&10), "a fresh consent registers");
}

/// A registered v2 card whose window closed leaves the registry.
#[test]
fn a_stale_v2_card_is_swept_from_the_registry() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let w = molt_core::chain::RESTORE_CONSENT_WINDOW;
    let mut b = Builder::new(&["petra", "walter", "dora"], 3);
    for id in 0..w - 1 {
        b.commit_applied(100 + id, &["petra", "walter", "dora"]);
    }
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    register_v2(&mut walter, &b, 7, &"dd".repeat(32), 0);
    assert!(walter.chain.proposal_changes.contains_key(&7), "the last fresh height registers");
    b.commit_applied(100 + w, &["petra", "walter", "dora"]);
    let block = b.blocks.last().cloned().expect("block");
    assert!(walter.append_committed_block(block.clone()));
    walter.after_block_applied(&block);
    assert!(!walter.chain.proposal_changes.contains_key(&7), "a stale card is swept");
}

/// The coordinator's swept card takes its recovery with it: the seat is no
/// longer in flight (R3), and no progress is reported for it.
#[test]
fn a_swept_v2_card_drops_the_coordinators_pending_recovery() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let w = molt_core::chain::RESTORE_CONSENT_WINDOW;
    let mut b = Builder::new(&["petra", "walter", "dora"], 3);
    for id in 0..w - 1 {
        b.commit_applied(100 + id, &["petra", "walter", "dora"]);
    }
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &rid, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let id = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], &consent, "")
        .expect("the last fresh height proposes");
    assert!(coord.readmission_in_flight("dora"), "in flight while the card can seal");
    b.commit_applied(100 + w, &["petra", "walter", "dora"]);
    let block = b.blocks.last().cloned().expect("block");
    assert!(coord.append_committed_block(block.clone()));
    coord.after_block_applied(&block);
    assert!(!coord.chain.proposal_changes.contains_key(&id), "the stale card is swept");
    assert!(!coord.recovery.pending.contains_key("dora"), "its recovery goes with it");
    assert!(!coord.readmission_in_flight("dora"), "the seat is no longer in flight");
}

/// A swept card leaves a live sibling's recovery alone: the pending entry
/// is per seat, and the other card can still seal.
#[test]
fn a_swept_v2_card_keeps_a_live_siblings_pending_recovery() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let w = molt_core::chain::RESTORE_CONSENT_WINDOW;
    let mut b = Builder::new(&["petra", "walter", "dora"], 3);
    for id in 0..w - 1 {
        b.commit_applied(100 + id, &["petra", "walter", "dora"]);
    }
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &rid, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let stale = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], &consent, "")
        .expect("the last fresh height proposes");
    let fresh = consent_v2_for(&b, "dora", "", &[], w - 1, &"cc".repeat(32));
    let proof = crate::make_seat_proof(b.key("dora"), "u", kp_hex, &rid, "", &[]);
    let live = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "u", &proof, "", &[], &fresh, "")
        .expect("a fresh sibling proposes");
    b.commit_applied(100 + w, &["petra", "walter", "dora"]);
    let block = b.blocks.last().cloned().expect("block");
    assert!(coord.append_committed_block(block.clone()));
    coord.after_block_applied(&block);
    assert!(!coord.chain.proposal_changes.contains_key(&stale), "the stale card is swept");
    assert!(coord.chain.proposal_changes.contains_key(&live), "the sibling stays");
    assert!(coord.recovery.pending.contains_key("dora"), "and keeps the recovery");
}

/// Petra coordinates dora's v2 restore one height before its window closes;
/// `foreign` is a consent-less card for dora some other node planted.
fn coordinator_with_a_foreign_card() -> (Builder, crate::State, u64, ChainChange) {
    let w = molt_core::chain::RESTORE_CONSENT_WINDOW;
    let mut b = Builder::new(&["petra", "walter", "dora"], 3);
    for id in 0..w - 1 {
        b.commit_applied(100 + id, &["petra", "walter", "dora"]);
    }
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &rid, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let own = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], &consent, "")
        .expect("the last fresh height proposes");
    let foreign = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: None,
        relays: Vec::new(),
        consent: None,
    };
    coord.chain.proposal_changes.insert(own + 1_000, foreign.clone());
    (b, coord, own, foreign)
}

/// Only this node's own card carries its recovery: a card someone else
/// registered for the seat neither keeps a swept recovery in flight (R3)
/// nor, once it seals, re-keys with the dead request's KeyPackage.
#[test]
fn a_foreign_card_neither_keeps_nor_consumes_the_coordinators_recovery() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let w = molt_core::chain::RESTORE_CONSENT_WINDOW;
    let (mut b, mut coord, own, foreign) = coordinator_with_a_foreign_card();
    b.commit_applied(100 + w, &["petra", "walter", "dora"]);
    let block = b.blocks.last().cloned().expect("block");
    assert!(coord.append_committed_block(block.clone()));
    coord.after_block_applied(&block);
    assert!(!coord.chain.proposal_changes.contains_key(&own), "the own card is swept");
    assert!(!coord.recovery.pending.contains_key("dora"), "its recovery goes with it");
    assert_eq!(coord.session.notice, "recover-refused:dora:restore consent is stale - mint a new one");
    assert!(!coord.readmission_in_flight("dora"), "a foreign card keeps nothing in flight");

    let height = u64::try_from(b.blocks.len()).expect("height");
    coord.after_block_applied(&b.seal(height, foreign, &["petra", "walter", "dora"]));
    assert!(coord.recovery.swept.contains_key("dora"), "no re-key with the dead request");
}

/// Another card for the seat sealing re-keys nothing here (that is its
/// coordinator's job) and sets this node's recovery aside: kept for its own
/// card, no longer holding the seat in flight.
#[test]
fn a_foreign_restore_block_sets_the_coordinators_recovery_aside() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (b, mut coord, _, foreign) = coordinator_with_a_foreign_card();
    let height = u64::try_from(b.blocks.len()).expect("height");
    coord.after_block_applied(&b.seal(height, foreign, &["petra", "walter", "dora"]));
    assert!(!coord.recovery.pending.contains_key("dora"), "no longer pending");
    assert!(coord.recovery.swept.contains_key("dora"), "not consumed by another card's seal");
}

/// A card swept as dead that seals after all (a reorg re-served it) still
/// gets this coordinator's Welcome: the swept recovery is kept aside.
#[test]
fn a_swept_card_that_seals_after_all_still_rekeys() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let w = molt_core::chain::RESTORE_CONSENT_WINDOW;
    let (mut b, mut coord, own, _) = coordinator_with_a_foreign_card();
    let card = coord.chain.proposal_changes.get(&own).cloned().expect("own card");
    b.commit_applied(100 + w, &["petra", "walter", "dora"]);
    let block = b.blocks.last().cloned().expect("block");
    assert!(coord.append_committed_block(block.clone()));
    coord.after_block_applied(&block);
    assert!(!coord.recovery.pending.contains_key("dora"), "swept");
    assert!(coord.recovery.swept.contains_key("dora"), "kept aside");

    let height = u64::try_from(b.blocks.len()).expect("height");
    coord.after_block_applied(&b.seal(height, card, &["petra", "walter", "dora"]));
    assert!(!coord.recovery.swept.contains_key("dora"), "the re-key consumed the swept recovery");
    assert!(!coord.recovery.pending.contains_key("dora"), "and left nothing in flight");
}

/// A survivor one block behind the minter registers the card instead of
/// calling it stale, and auto-signs once it reaches the anchor.
#[test]
fn a_lagging_survivor_registers_and_signs_a_v2_card_on_arrival() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    register_v2(&mut walter, &b, 7, &"dd".repeat(32), 1);
    assert!(walter.chain.proposal_changes.contains_key(&7), "not yet reachable is not stale");
    b.commit_applied(100, &["petra", "walter", "dora"]);
    let block = b.blocks.last().cloned().expect("block");
    assert!(walter.append_committed_block(block.clone()));
    walter.after_block_applied(&block);
    assert!(
        walter.chain.pending_sigs.get(&7).is_some_and(|p| p.height == 2 && p.sigs.iter().any(|a| a.member == "walter")),
        "the survivor signs once the anchor is reached"
    );
}

/// The chain IS the replay register (field storm 2026-08-24): every
/// anchor that was ever anchored — genesis or a Restored block — refuses
/// a replayed self-service request; a fresh salt passes.
#[test]
fn a_chain_known_anchor_is_a_replay() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let genesis_anchor = "cc".repeat(32);
    assert!(petra.anchor_seen_in_chain(&genesis_anchor), "genesis anchors count");
    let consent = consent_for(&b, "walter", "ab");
    petra.propose_membership(
        MembershipOp::Restored,
        "walter",
        &b.pk("walter"),
        Some("ab".to_string()),
        Vec::new(),
        Some(consent),
    );
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "sealed");
    assert!(petra.anchor_seen_in_chain("ab"), "a Restored block's anchor counts");
    assert!(!petra.anchor_seen_in_chain(&"99".repeat(32)), "a fresh salt passes");
    assert!(!petra.anchor_seen_in_chain(""), "empty is never a hit");
}

/// The coordinator's vote report toward the waiting rejoiner
/// (recovery_auto_approval.md §4): roster in roster order, the counted
/// voices (its own co-signature + the consent), the threshold — and
/// nothing for a proposal it does not coordinate.
#[test]
fn the_coordinator_reports_the_vote_progress_for_a_pending_recovery() {
    let b = Builder::new(&["petra", "walter", "dora"], 3);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let rid = b.republic_id.clone();
    let ticket = "recovery-ticket-xyz";
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), ticket, kp_hex, &rid, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let id = coord
        .verify_and_propose_restore(
            "dora",
            &b.pk("dora"),
            kp_hex,
            ticket,
            &proof,
            "",
            &[],
            &consent,
            "",
        )
        .expect("a valid request proposes");
    let report = coord.recover_progress_for(id).expect("a coordinated recovery reports");
    assert_eq!(report.member, "dora");
    assert_eq!(report.need, 3);
    assert_eq!(report.roster, vec!["petra", "walter", "dora"], "roster order");
    assert_eq!(
        report.approved,
        vec!["dora", "petra"],
        "the coordinator's co-signature and the consent are counted; walter is not"
    );
    // a proposal this node does not coordinate reports nothing
    assert!(coord.recover_progress_for(id + 1).is_none());
}

/// The auto-approval trusts NOTHING the coordinator claims: a consent
/// that does not verify against the seat's anchored key never auto-signs
/// (a malicious coordinator would otherwise harvest m unattended
/// signatures for a block the verifier then rejects — or worse, for a
/// change nobody consented to).
#[test]
fn a_forged_consent_never_auto_signs() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    // signed by the WRONG seat's key (petra's), claiming dora's consent
    let forged = molt_storage::identity_sign(
        b.key("petra"),
        &molt_core::chain::restore_consent_bytes(&b.republic_id, "dora", &b.pk("dora"), ""),
    );
    walter.receive_membership_proposal(
        7,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        None,
        Vec::new(),
        Some(forged),
    );
    assert!(
        !walter
            .chain.pending_sigs
            .get(&7)
            .is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "a forged consent must wait for a human, never auto-sign"
    );
}

/// A restore claiming a transport anchor another living seat already
/// holds (or one that is not even canonical) never auto-signs — the
/// coordinator's ingest checks this, but auto-approval re-checks it
/// because it must not trust the coordinator.
#[test]
fn a_restore_claiming_a_foreign_anchor_never_auto_signs() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    // every Builder seat carries this anchor — dora claiming it collides
    // with petra's and walter's living seats (and a non-canonical string
    // refuses on the same guard ladder)
    let taken = "cc".repeat(32);
    let consent = consent_for(&b, "dora", &taken);
    walter.receive_membership_proposal(
        7,
        MembershipOp::Restored,
        "dora",
        &b.pk("dora"),
        Some(taken),
        Vec::new(),
        Some(consent),
    );
    assert!(
        !walter
            .chain.pending_sigs
            .get(&7)
            .is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "an anchor collision must wait for a human, never auto-sign"
    );
}

/// R5 — the re-join gate: a declaration that shares no relay with some
/// member is refused, NAMING the relay the others must add — that
/// message is the whole feature. The same declaration passes once the
/// pool carries the relay.
#[test]
fn a_rejoin_over_a_foreign_relay_is_refused_naming_it() {
    let ticket = "recovery-ticket-r5";
    let declared = vec!["wss://relay.two.example".to_string()];

    // republic pool: relay.one only — dora's declared relay bridges nobody
    let b = Builder::new_on_relays(
        &["petra", "walter", "dora"],
        2,
        vec!["wss://relay.one".to_string()],
    );
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(
        b.key("dora"),
        ticket,
        kp_hex,
        &b.republic_id,
        "",
        &declared,
    );
    let err = coord
        .verify_and_propose_restore(
            "dora",
            &b.pk("dora"),
            kp_hex,
            ticket,
            &proof,
            "",
            &declared,
            "",
            "",
        )
        .expect_err("a declaration bridging nobody must be refused");
    assert!(
        err.contains("wss://relay.two.example") && err.contains("add"),
        "the refusal names the relay the others must add: {err}"
    );

    // the SAME declaration passes once the pool carries the relay
    let b2 = Builder::new_on_relays(
        &["petra", "walter", "dora"],
        2,
        vec!["wss://relay.one".to_string(), "wss://relay.two.example".to_string()],
    );
    let mut coord2 = chain_signer("petra", &b2, b2.blocks.clone());
    let kp_hex = &kp_hex_for(&b2, "dora");
    let proof2 = crate::make_seat_proof(
        b2.key("dora"),
        ticket,
        kp_hex,
        &b2.republic_id,
        "",
        &declared,
    );
    let id = coord2
        .verify_and_propose_restore(
            "dora",
            &b2.pk("dora"),
            kp_hex,
            ticket,
            &proof2,
            "",
            &declared,
            "",
            "",
        )
        .expect("the same declaration passes once the pool carries it");
    // …and the block carries the seat's OWN declaration (its ledger entry)
    assert!(matches!(
        coord2.chain.proposal_changes.get(&id),
        Some(ChainChange::Membership { relays, .. }) if *relays == declared
    ));
}

/// When a `Restored` block commits, the coordinator (the node holding the
/// pending recovery for that member) consumes it to drive the MLS re-key;
/// a node without a pending recovery for that member does nothing. Here
/// there is no runtime group, so the re-key is a logged no-op — but the
/// trigger CONDITION (consume the pending recovery on commit) is exercised.
#[test]
fn a_restored_commit_triggers_the_coordinators_rekey() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let walter_pk = b.pk("walter");
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    // build a Restored block for walter and hand it to the coordinator
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "walter".to_string(),
        identity_pk: walter_pk,
        nostr_pk: None,
        relays: Vec::new(),
        consent: None,
    };
    coord.recovery.pending.insert(
        "walter".to_string(),
        PendingRecovery {
            key_package: "beef".to_string(),
            reply: String::new(),
            card: change.clone(),
            ticket: String::new(),
            sealed: None,
            held_since: None,
            started: 0,
        },
    );
    let block = b.seal(1, change, &["petra", "walter"]);
    coord.receive_block(block);

    assert_eq!(coord.chain.head.as_ref().expect("head").height, 1);
    assert!(
        !coord.recovery.pending.contains_key("walter"),
        "the coordinator consumed the pending recovery on the Restored commit"
    );
}

/// A three-member MLS group (`coord`, `walter`, `dora`) — the shape a
/// coordinator re-keys from.
fn mls_trio() -> (molt_net::MlsMember, molt_net::MlsMember, molt_net::MlsMember) {
    let key = |n: u8| SigningKey::from_bytes(&[n; 32]);
    let mut coord = molt_net::MlsMember::new(&key(1), "coord").expect("coord");
    let walter = molt_net::MlsMember::new(&key(2), "walter").expect("walter");
    let dora = molt_net::MlsMember::new(&key(3), "dora").expect("dora");
    coord.create_group().expect("create");
    let welcome = coord
        .add_members(&[
            walter.key_package().expect("walter kp"),
            dora.key_package().expect("dora kp"),
        ])
        .expect("add")
        .expect("welcome");
    let (mut walter, mut dora) = (walter, dora);
    walter.join_from_welcome(&welcome).expect("walter joins");
    dora.join_from_welcome(&welcome).expect("dora joins");
    (coord, walter, dora)
}

/// **The Nostr re-key seals under the epoch its recipients are still at**
/// (N4b step 6c, the `9900f36` lesson re-pinned at the production entry
/// point).
///
/// A receiver's exporter ring reaches BACKWARD only. So a commit whose
/// outer layer is sealed at the epoch the coordinator just moved TO is
/// opaque to exactly the members it exists to move forward — and the
/// whole recovery is undeliverable, silently, because an opaque frame
/// looks like relay spam. The negative half is the test: the NEW epoch's
/// exporter must NOT open it.
#[test]
fn a_nostr_rekey_commit_opens_for_the_survivors_it_is_meant_for() {
    // dora is the SURVIVOR here — walter is the seat being restored, and
    // its old leaf is evicted by the very commit under test
    let (coord, _walter, survivor) = mls_trio();
    // walter lost everything and re-derives the SAME identity
    let returning =
        molt_net::MlsMember::new(&SigningKey::from_bytes(&[2u8; 32]), "walter").expect("kp");
    let kp = returning.key_package().expect("key package");

    let survivor_secrets = {
        let mut v = vec![survivor.exporter_secret().expect("survivor exporter")];
        v.extend_from_slice(survivor.exporter_ring());
        v
    };
    let mls = std::sync::Mutex::new(coord);
    let rekey = nostr_rekey(&mls, "walter", &kp, 1_759_000_000).expect("the re-key runs");

    // the commit, sealed the way the delivery task seals it…
    let sealed = molt_net::envelope::seal_outer(&rekey.prev_exporter, &rekey.commit)
        .expect("seal the commit");
    assert!(
        molt_net::envelope::open_outer(&survivor_secrets, &sealed).is_ok(),
        "a survivor that has NOT yet merged the commit cannot open it - the whole \
         re-key is undeliverable to exactly the members it is for"
    );
    // …and the counter-case: the epoch the coordinator moved TO must not
    // be what it sealed under, or the assertion above passes by accident
    let new_epoch = mls.lock().expect("lock").exporter_secret().expect("new exporter");
    assert_ne!(
        new_epoch, rekey.prev_exporter,
        "the commit was sealed at the coordinator's NEW epoch - backward-only \
         exporter rings make that opaque to every survivor"
    );
}

/// The re-key carries the stamp it was pinned at, so the original publish
/// and every resend share one `h` window.
#[test]
fn the_rekey_carries_the_stamp_it_was_pinned_at() {
    let (coord, _survivor, _dora) = mls_trio();
    let returning =
        molt_net::MlsMember::new(&SigningKey::from_bytes(&[2u8; 32]), "walter").expect("kp");
    let kp = returning.key_package().expect("key package");

    let pinned = 1_759_123_456;
    let mls = std::sync::Mutex::new(coord);
    let rekey = nostr_rekey(&mls, "walter", &kp, pinned).expect("the re-key runs");
    assert_eq!(
        rekey.stamp, pinned,
        "the re-key must carry its own pinned stamp - the delivery has no other source for it"
    );
}

/// The Welcome really admits the returning seat: it is the whole point of
/// the re-key, and a commit that produced an unusable Welcome would still
/// satisfy both tests above.
#[test]
fn the_rekey_welcome_puts_the_returning_seat_back_in_the_group() {
    let (coord, _walter, mut survivor) = mls_trio();
    let mut returning =
        molt_net::MlsMember::new(&SigningKey::from_bytes(&[2u8; 32]), "walter").expect("kp");
    let kp = returning.key_package().expect("key package");

    let mls = std::sync::Mutex::new(coord);
    let rekey = nostr_rekey(&mls, "walter", &kp, 1_759_000_000).expect("the re-key runs");

    // the survivor merges the commit and reaches the new epoch
    match survivor.decrypt(&rekey.commit).expect("survivor processes the commit") {
        molt_net::mls::MlsIncoming::Commit { .. } => {}
        other => panic!("expected a commit, got {other:?}"),
    }
    returning.join_from_welcome(&rekey.welcome).expect("the seat rejoins");
    // …and the two can now talk, which is what "recovered" means
    let ct = returning.encrypt(b"back").expect("encrypt");
    match survivor.decrypt(&ct).expect("survivor reads the rejoiner") {
        molt_net::mls::MlsIncoming::Application { from, plaintext } => {
            assert_eq!(from, "walter");
            assert_eq!(plaintext, b"back");
        }
        other => panic!("expected an application message, got {other:?}"),
    }
}

/// **Re-mint failover, engine level: a survivor (or a restarted, amnesiac
/// coordinator) adopting a committed `Restored` block it holds NO pending
/// recovery for is inert.** The chain extends normally, but
/// `coordinator_rekey` never runs: nothing is recorded (no
/// `WorkspaceEvent::MlsCommit` broadcast), the mesh window is not armed,
/// and a pending recovery for a DIFFERENT member is left untouched. This
/// is the crash-before-re-key case: the block committed, the coordinator
/// died, and the re-mint failover's second round supplies the re-key.
#[test]
fn a_restored_commit_without_a_pending_recovery_is_inert() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let walter_pk = b.pk("walter");
    let mut node = chain_signer("petra", &b, b.blocks.clone());
    // a pending recovery for ANOTHER member must survive walter's commit
    node.recovery.pending.insert(
        "dora".to_string(),
        PendingRecovery {
            key_package: "beef".to_string(),
            reply: String::new(),
            ticket: String::new(),
            card: ChainChange::Membership {
                op: MembershipOp::Restored,
                member: "dora".to_string(),
                identity_pk: b.pk("dora"),
                nostr_pk: None,
                relays: Vec::new(),
                consent: None,
            },
            sealed: None,
            held_since: None,
            started: 0,
        },
    );
    let seq_before = node.next_seq;

    // a Restored block for walter — committed elsewhere — arrives; this
    // node holds no pending recovery for walter
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "walter".to_string(),
        identity_pk: walter_pk,
        nostr_pk: None,
        relays: Vec::new(),
        consent: None,
    };
    let block = b.seal(1, change, &["petra", "walter"]);
    node.receive_block(block);

    // the chain extends …
    assert_eq!(node.chain.head.as_ref().expect("head").height, 1);
    // … but the re-key trigger stayed inert: no envelope of any kind was
    // recorded (make_env is the only seq stamp, so an MlsCommit broadcast
    // or a chat notice would have advanced next_seq) …
    assert_eq!(node.next_seq, seq_before, "no MlsCommit/notice was recorded");
    // … the recovery mesh window was never armed …
    assert!(node.recovery.mesh_window.is_empty());
    // … and only walter's (absent) entry was consulted — dora's pending
    // recovery is untouched
    assert!(node.recovery.pending.contains_key("dora"));
}

/// A rejoiner adopts the chain before the day's gossip replays: a restore
/// proposal whose block is already sealed must arrive settled, never as an
/// open vote (field 2026-09-12: three stale "Restore seat" cards).
#[test]
fn a_restore_proposal_already_sealed_arrives_settled() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (_, anchor) = molt_net::nostr_identity(&[7u8; 16], "restore-ticket");
    let block = b.seal(
        1,
        ChainChange::Membership {
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: Some(anchor.clone()),
            relays: Vec::new(),
            consent: None,
        },
        &["petra", "walter"],
    );
    b.push(block);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(7),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: Some(anchor),
            relays: Vec::new(),
            consent: None,
        },
    );
    let card = walter.proposals.get(&7).expect("the card exists");
    assert_ne!(card.state, ProposalState::Proposed, "a sealed restore is no open vote");
}

/// A KeyPackage that is not the seat's own (a foreign signature key, or
/// another seat's name) is refused before anything is proposed: survivors
/// refuse such a leaf, so re-keying with it strands the coordinator alone.
#[test]
fn a_restore_with_a_key_package_not_bound_to_the_seat_is_refused() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let ticket = "recovery-ticket-kp";
    let try_kp = |coord: &mut crate::State, kp: &str| {
        let proof = crate::make_seat_proof(b.key("dora"), ticket, kp, &b.republic_id, "", &[]);
        coord.verify_and_propose_restore("dora", &b.pk("dora"), kp, ticket, &proof, "", &[], "", "")
    };
    let foreign_key = hex::encode(
        molt_net::MlsMember::new(b.key("petra"), "dora")
            .expect("mls")
            .key_package()
            .expect("kp"),
    );
    assert!(try_kp(&mut coord, &foreign_key).is_err(), "dora's name under petra's key");
    let other_name = hex::encode(
        molt_net::MlsMember::new(b.key("dora"), "walter")
            .expect("mls")
            .key_package()
            .expect("kp"),
    );
    assert!(try_kp(&mut coord, &other_name).is_err(), "dora's key under walter's name");
    assert!(try_kp(&mut coord, "beef").is_err(), "not a key package");
    assert!(coord.recovery.pending.is_empty(), "nothing registered");
    try_kp(&mut coord, &kp_hex_for(&b, "dora")).expect("the seat's own key package passes");
}

/// A Restored change no recovery could seal must not enter the registry:
/// a swapped identity, a consent that does not verify, a reserved Joined,
/// or a second consent-less card for the same seat.
#[test]
fn an_unsealable_membership_proposal_is_not_registered() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let restored = |id: u64, identity_pk: String, consent: Option<String>| {
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(id),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk,
            nostr_pk: None,
            relays: Vec::new(),
            consent,
        }
    };
    wire(&mut walter, "petra", 1, restored(11, "00".to_string(), None));
    wire(&mut walter, "petra", 2, restored(12, b.pk("dora"), Some(consent_for(&b, "erika", ""))));
    wire(
        &mut walter,
        "petra",
        3,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(13),
            op: MembershipOp::Joined,
            member: "mallory".to_string(),
            identity_pk: "ab".repeat(32),
            nostr_pk: None,
            relays: Vec::new(),
            consent: None,
        },
    );
    wire(&mut walter, "petra", 4, restored(14, b.pk("dora"), None));
    wire(&mut walter, "petra", 5, restored(15, b.pk("dora"), None));
    for id in [11, 12, 13, 15] {
        assert!(!walter.chain.proposal_changes.contains_key(&id), "{id} registered");
        assert!(!walter.proposals.contains_key(&id), "{id} carded");
    }
    assert!(walter.chain.proposal_changes.contains_key(&14), "one consent-less card stays votable");
}

/// One re-admission at a time (R3) must not be a lever for any member:
/// a consent-less card another node planted does not block this node's
/// verified recovery, while a genuine consented one in flight still does.
#[test]
fn a_planted_restore_card_does_not_block_a_recovery() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 3);
    let request = |walter: &mut crate::State, ticket: &str| {
        walter.recovery.tickets.insert(ticket.to_string(), "dora".to_string());
        let kp = kp_hex_for(&b, "dora");
        let proof = crate::make_seat_proof(b.key("dora"), ticket, &kp, &b.republic_id, "", &[]);
        walter
            .cmd_net_recover_requested(
                "dora".to_string(),
                b.pk("dora"),
                kp,
                ticket.to_string(),
                proof,
                String::new(),
                Vec::new(),
                consent_for(&b, "dora", ""),
                String::new(),
                String::new(),
                (false, 0, vec![molt_core::chain::CHAIN_LOCK_CAP.to_string()]),
                None,
            )
            .expect("ack");
        walter.recovery.pending.contains_key("dora")
    };

    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(21),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: None,
        },
    );
    assert!(request(&mut walter, "t-1"), "a planted card does not block the recovery");

    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(22),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: Some(consent_for(&b, "dora", "")),
        },
    );
    assert!(!request(&mut walter, "t-2"), "a consented re-admission in flight still blocks");
}

/// One member's own restore cards must not exhaust the registry for every
/// other seat: the bound is per seat, so a flood of self-consented cards
/// leaves another seat's genuine recovery votable.
#[test]
fn a_flood_of_one_seats_restore_cards_leaves_room_for_another_seat() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let restore = |id: u64, member: &str, relay: String| WorkspaceEvent::MembershipProposed {
        id: ProposalId(id),
        op: MembershipOp::Restored,
        member: member.to_string(),
        identity_pk: b.pk(member),
        nostr_pk: None,
        relays: vec![relay],
        consent: Some(consent_for(&b, member, "")),
    };
    for i in 0..16u64 {
        wire(&mut walter, "erika", i + 1, restore(31 + i, "erika", format!("wss://r{i}.example")));
    }
    let erika_cards = walter
        .chain
        .proposal_changes
        .values()
        .filter(|c| matches!(c, ChainChange::Membership { member, .. } if member == "erika"))
        .count();
    assert!(erika_cards < 16, "the flood is bounded per seat");
    wire(&mut walter, "petra", 100, restore(60, "dora", "wss://relay.one".to_string()));
    assert!(
        walter.chain.proposal_changes.contains_key(&60),
        "dora's recovery is registered despite erika's flood"
    );
}

/// A member's status frame as it lands from the wire, with `caps`.
fn announce(st: &mut crate::State, from: &str, caps: &[&str]) {
    st.cmd_net_mirror_decl(
        &from.to_string(),
        true,
        0,
        0,
        caps.iter().map(|c| (*c).to_string()).collect(),
        0,
        "",
    )
    .expect("declaration");
}

/// The consent a rejoiner signs from what `coord` would mint for dora.
fn minted_consent_kind(coord: &crate::State, b: &Builder) -> crate::chain::ConsentKind {
    let anchor = coord.consent_anchor_for("dora");
    let consent = crate::founding::make_restore_consent(
        b.key("dora"),
        &b.republic_id,
        "dora",
        &b.pk("dora"),
        "",
        &[],
        anchor.as_ref(),
    );
    let height = coord.chain.head.as_ref().expect("head").height + 1;
    crate::chain::verify_restore_consent(&b.republic_id, &b.pk("dora"), height, "dora", None, &[], &consent)
        .expect("the consent verifies")
}

const ROSTER: [&str; 3] = ["petra", "walter", "dora"];

/// §7e version skew: one seat that never announced the v2 capability, or
/// announced a status without the field (an older build), keeps the mint
/// at v1.
#[test]
fn a_seat_without_the_v2_capability_keeps_the_consent_at_v1() {
    let cap = molt_core::chain::RESTORE_CONSENT_V2_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    assert!(petra.consent_anchor_for("dora").is_none(), "nobody announced");
    announce(&mut petra, "walter", &[cap]);
    assert!(petra.consent_anchor_for("dora").is_none(), "dora never announced");
    announce(&mut petra, "dora", &[]);
    assert!(petra.consent_anchor_for("dora").is_none(), "an old peer is not capable");
    assert_eq!(minted_consent_kind(&petra, &b), crate::chain::ConsentKind::V1);
}

/// Every other seat announced the capability (this node is capable by
/// running this build): the mint carries the anchor, the consent is v2.
#[test]
fn every_seat_announcing_the_v2_capability_mints_a_v2_consent() {
    let cap = molt_core::chain::RESTORE_CONSENT_V2_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    announce(&mut petra, "walter", &["something-else", cap]);
    announce(&mut petra, "dora", &[cap]);
    assert!(petra.consent_anchor_for("dora").is_some());
    assert!(matches!(minted_consent_kind(&petra, &b), crate::chain::ConsentKind::V2 { .. }));
    // a later status without the field (a downgrade) withdraws it
    announce(&mut petra, "walter", &[]);
    assert!(petra.consent_anchor_for("dora").is_none(), "the last status wins");
}

/// Only capabilities this build knows are kept: a peer's oversized list
/// must not push `prefs.toml` past its read cap (which would reset every
/// local pref at the next open).
#[test]
fn only_known_capabilities_reach_the_prefs() {
    let cap = molt_core::chain::RESTORE_CONSENT_V2_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    let junk: Vec<String> = (0..2_000).map(|i| format!("future-cap-{i:040}")).collect();
    let mut caps: Vec<&str> = junk.iter().map(String::as_str).collect();
    caps.push(cap);
    announce(&mut petra, "walter", &caps);
    announce(&mut petra, "dora", &junk.iter().map(String::as_str).collect::<Vec<_>>());
    let known = &petra.active.as_ref().expect("active").prefs.seat_caps;
    assert_eq!(known.get("walter"), Some(&vec![cap.to_string()]));
    assert_eq!(known.get("dora"), Some(&Vec::new()), "unknown capabilities only = declared without any");
    let active = petra.active.take().expect("active");
    active.handle.close(None);
    assert_eq!(molt_storage::read_prefs(&dir).seat_caps.get("walter"), Some(&vec![cap.to_string()]));
}

/// The mirror revision lives in `transport.state`, which a recovered seat
/// starts over: its capabilities follow every declaration, whatever its
/// revision, so a downgrade (or an upgrade) after a recovery is seen.
#[test]
fn capabilities_follow_a_declaration_with_a_lower_revision() {
    let cap = molt_core::chain::RESTORE_CONSENT_V2_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    let decl = |st: &mut crate::State, from: &str, rev: u64, caps: &[&str]| {
        st.cmd_net_mirror_decl(&from.to_string(), true, 0, rev, caps.iter().map(|c| (*c).to_string()).collect(), 0, "")
            .expect("declaration");
    };
    decl(&mut petra, "walter", 1_700_000_000, &[cap]);
    decl(&mut petra, "dora", 1_700_000_000, &[cap]);
    assert!(petra.consent_anchor_for("dora").is_some());
    decl(&mut petra, "walter", 0, &[]);
    assert!(petra.consent_anchor_for("dora").is_none(), "a restored older build withdraws it");
    decl(&mut petra, "walter", 0, &[cap]);
    assert!(petra.consent_anchor_for("dora").is_some(), "a restored newer build announces it");
}

/// The last seen capability lives in `prefs.toml`, so a reopened node (or
/// a restored backup) mints v2 before any peer speaks again.
#[test]
fn the_v2_capability_survives_a_reopen() {
    let cap = molt_core::chain::RESTORE_CONSENT_V2_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    announce(&mut petra, "walter", &[cap]);
    announce(&mut petra, "dora", &[cap]);
    let active = petra.active.take().expect("active");
    active.handle.close(None);
    drop(petra);
    let ws = crate::tests::support::reopen(&dir);
    let mut back = chain_signer("petra", &b, b.blocks.clone());
    assert!(back.consent_anchor_for("dora").is_none(), "no prefs, no capability");
    back.next_seq = ws.next_seq;
    back.active = Some(crate::ActiveStorage {
        id: "w-store".to_string(),
        dir: dir.clone(),
        prefs: molt_storage::read_prefs(&dir),
        handle: molt_storage::start_writer(ws),
    });
    assert!(back.consent_anchor_for("dora").is_some(), "the capability came back from disk");
}

/// S4a: a sealed restore whose seat was never heard from since is
/// recognized by its own latest anchor only.
#[test]
fn an_unfinished_restore_is_recognized_by_its_anchor() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let anchor = "ab".repeat(32);
    b.commit_restored("dora", &anchor, &["petra", "walter"]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let height = walter.chain.blocks.last().expect("block").height;
    walter.chain.block_ts.insert(height, 1_000);
    assert!(walter.restore_never_finished("dora", &anchor));
    assert!(!walter.restore_never_finished("dora", &"cd".repeat(32)), "only its own anchor");
    assert!(!walter.restore_never_finished("petra", &anchor), "only the restored seat");
}

/// B3 fixture: `st`'s presence clock reads `now`, and it heard `member` at
/// `at` (an active workspace entry carrying the roster's pills).
pub(crate) fn heard(st: &mut crate::State, member: &str, at: u64, now: u64) {
    st.presence.clock_override = Some(now);
    let id = "w-gate".to_string();
    if st.session.workspaces.iter().all(|w| w.id != id) {
        st.session.active_workspace = id.clone();
        let members = molt_core::roster_members(&st.roster(), now, |_| molt_core::MemberInfo::NEVER);
        st.session.workspaces.push(molt_core::WorkspaceInfo {
            id: id.clone(),
            name: "Gate".to_string(),
            detail: "2-of-3".to_string(),
            synced: true,
            state: 0,
            last_sync_min: 0,
            sync_queue: 0,
            s3: false,
            size_kib: 0,
            last_backup_min: molt_core::WorkspaceInfo::NEVER,
            backup_checked_min: molt_core::WorkspaceInfo::NEVER,
            backup_copies: 0,
            backup_error: String::new(),
            has_seed: false,
            dao_key: false,
            net: "none".to_string(),
            encrypted: false,
            restored: false,
            members,
            agenda: String::new(),
        });
    }
    let entry = st.session.workspaces.iter_mut().find(|w| w.id == id).expect("entry");
    if let Some(m) = entry.members.iter_mut().find(|m| m.name == member) {
        m.last_seen = at;
    } else {
        entry.members.push(molt_core::MemberInfo { name: member.to_string(), last_seen: at, state: 0, sync: String::new() });
    }
}

/// **B3: no restore of a seat heard seconds ago.** The field restored live
/// seats: each re-key evicted a running node. A seat heard within the
/// silence window is refused at ingest with `seat still active`; once it is
/// silent, the same request proposes.
#[test]
fn a_restore_of_a_seat_heard_seconds_ago_is_refused() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &b.republic_id, "", &[]);
    heard(&mut coord, "dora", 10_000 - 10, 10_000);
    let refused = coord.verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "");
    assert_eq!(refused, Err("seat still active".to_string()));
    assert!(coord.recovery.pending.is_empty() && coord.chain.proposal_changes.is_empty(), "nothing proposed");
    heard(&mut coord, "dora", 10_000 - 10, 10_000 + 120);
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "")
        .expect("a silent seat restores");
}

/// **B3: a coordinator that sees a fork restores nobody** - its restore
/// would land on a branch the others do not hold (field N1/N2).
#[test]
fn a_diverged_coordinator_refuses_a_restore() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &b.republic_id, "", &[]);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    heard(&mut coord, "walter", 10_000, 10_000);
    coord.chain.diverged.insert(
        "walter".to_string(),
        molt_core::ChainDivergence { peer: "walter".to_string(), since_height: 0, seen_ts: 1 },
    );
    let refused = coord.verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "");
    assert_eq!(refused, Err("chain diverged".to_string()));
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    coord.chain.fork_candidates.insert(1, b.blocks[0].clone());
    let refused = coord.verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "");
    assert_eq!(refused, Err("chain diverged".to_string()), "an unlinked fork candidate counts");
}

/// **A diverged seat gone silent blocks no restore** - least of all its
/// own: only its restored device could clear the entry. A diverged seat
/// still talking keeps blocking.
#[test]
fn a_silent_diverged_seat_does_not_block_its_own_restore() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &b.republic_id, "", &[]);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    heard(&mut coord, "walter", 10_000, 10_000);
    heard(&mut coord, "dora", 10_000 - 200, 10_000);
    coord.chain.diverged.insert(
        "dora".to_string(),
        molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 0, seen_ts: 1 },
    );
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "")
        .expect("the silent diverged seat restores");

    // a shorter activity window: dora is restorable, not yet silent
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    coord.seat_active.store(60, std::sync::atomic::Ordering::SeqCst);
    heard(&mut coord, "walter", 10_000, 10_000);
    heard(&mut coord, "dora", 10_000 - 90, 10_000);
    coord.chain.diverged.insert(
        "dora".to_string(),
        molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 0, seen_ts: 1 },
    );
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "")
        .expect("the restored seat's own entry does not count");

    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    heard(&mut coord, "walter", 10_000 - 200, 10_000);
    heard(&mut coord, "dora", 10_000 - 200, 10_000);
    coord.chain.diverged.insert(
        "walter".to_string(),
        molt_core::ChainDivergence { peer: "walter".to_string(), since_height: 0, seen_ts: 1 },
    );
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], "", "")
        .expect("another silent diverged seat blocks nothing");
}

/// **B3: the ingest gate answers through the ordinary refusal**: the
/// operator's `recover-refused` notice, the ticket left unspent.
#[test]
fn a_ticketed_request_on_a_fork_is_refused_and_keeps_its_ticket() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let kp_hex = kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", &kp_hex, &b.republic_id, "", &[]);
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    coord.recovery.tickets.insert("t".to_string(), "dora".to_string());
    heard(&mut coord, "walter", 10_000, 10_000);
    coord.chain.diverged.insert(
        "walter".to_string(),
        molt_core::ChainDivergence { peer: "walter".to_string(), since_height: 0, seen_ts: 1 },
    );
    coord
        .cmd_net_recover_requested(
            "dora".to_string(),
            b.pk("dora"),
            kp_hex,
            "t".to_string(),
            proof,
            String::new(),
            Vec::new(),
            String::new(),
            String::new(),
            String::new(),
            (false, 0, vec![molt_core::chain::CHAIN_LOCK_CAP.to_string()]),
            None,
        )
        .expect("ack");
    assert_eq!(coord.session.notice, "recover-refused:dora:chain diverged");
    assert!(coord.recovery.tickets.contains_key("t"), "the ticket stays live");
}

/// **B3: a coordinator on a fork mints no link**, and neither does one
/// that heard the seat seconds ago.
#[test]
fn a_link_is_not_minted_for_a_live_seat_or_on_a_fork() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    heard(&mut coord, "dora", 10_000 - 10, 10_000);
    // D3: a verdict known at mint time answers the command itself
    let refused = coord.cmd_recover_invite_start("dora".to_string(), false);
    assert!(
        matches!(&refused, Err(molt_core::MoltError::Recover(why)) if why == "seat still active"),
        "{refused:?}"
    );
    assert_eq!(coord.session.notice, "recovery-link-failed:seat still active");
    assert!(coord.recovery.tickets.is_empty(), "no ticket minted");
    heard(&mut coord, "dora", 10_000 - 10, 10_000 + 120);
    heard(&mut coord, "walter", 10_000 + 120, 10_000 + 120);
    coord.chain.diverged.insert(
        "walter".to_string(),
        molt_core::ChainDivergence { peer: "walter".to_string(), since_height: 0, seen_ts: 1 },
    );
    let refused = coord.cmd_recover_invite_start("dora".to_string(), false);
    assert!(
        matches!(&refused, Err(molt_core::MoltError::Recover(why)) if why == "chain diverged"),
        "{refused:?}"
    );
    assert_eq!(coord.session.notice, "recovery-link-failed:chain diverged");
}

/// **B3: a link-less request - an older build restoring itself - is
/// refused, never proposed**, and a relay replay of it is answered once.
#[test]
fn a_link_less_request_is_refused_and_never_proposed() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let kp_hex = kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "self", &kp_hex, &b.republic_id, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    for _ in 0..2 {
        coord
            .cmd_net_recover_requested(
                "dora".to_string(),
                b.pk("dora"),
                kp_hex.clone(),
                "self".to_string(),
                proof.clone(),
                String::new(),
                Vec::new(),
                consent.clone(),
                String::new(),
                String::new(),
                (false, 0, vec![molt_core::chain::CHAIN_LOCK_CAP.to_string()]),
                None,
            )
            .expect("ack");
    }
    assert!(coord.chain.proposal_changes.is_empty() && coord.recovery.pending.is_empty(), "never proposed");
    assert_eq!(coord.recovery.unsolicited_cooldown.len(), 1, "answered once");
}

/// **B3: a `Restored` card proposed elsewhere (an older peer has no gate)
/// does not seal here while the seat is active**, and this node does not
/// co-sign it; it seals once the seat has gone silent.
#[test]
fn a_restored_card_does_not_seal_while_the_seat_is_active() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut older = chain_signer("petra", &b, b.blocks.clone());
    older.config.self_cosign = false;
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), "t", kp_hex, &b.republic_id, "", &[]);
    let consent = consent_v2_for(&b, "dora", "", &[], 0, &"cc".repeat(32));
    let id = older
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, "t", &proof, "", &[], &consent, "")
        .expect("proposed");
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    heard(&mut walter, "dora", 10_000 - 10, 10_000);
    walter.receive_membership_proposal(id, MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), Some(consent));
    assert!(
        !walter.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter")),
        "no co-signature for the restore of a live seat"
    );
    let card = walter.chain.proposal_changes.get(&id).cloned().expect("card");
    let petra_sig = molt_storage::identity_sign(b.key("petra"), &molt_core::chain::approval_bytes(&b.republic_id, 1, &card));
    walter.receive_approval(id, "petra", 1, &petra_sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0, "held while dora is heard");
    assert!(walter.chain.proposal_changes.contains_key(&id), "the card stays open");
    // dora goes silent: the held approval and the held seal both go through
    heard(&mut walter, "dora", 10_000 - 10, 10_000 + 120);
    walter.retry_held_restore_approvals();
    walter.drain_held_seals();
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "sealed once the seat is silent");
    verify_chain(&walter.chain.blocks).expect("verifies");
}

/// F2: a node still catching up (a peer claims a higher head) judges a
/// restore card against an old head - it holds its automatic approval
/// and signs once level.
#[test]
fn a_node_that_is_behind_holds_its_restore_approval() {
    let b = Builder::new(&["petra", "walter", "dora"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.note_peer_height("petra", 40);
    register_v2(&mut walter, &b, 7, &"dd".repeat(32), 0);
    let signed = |w: &crate::State| w.chain.pending_sigs.get(&7).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));
    assert!(walter.chain.proposal_changes.contains_key(&7), "the card registers");
    assert!(!signed(&walter), "behind: held");
    walter.chain.peer_heights.clear();
    walter.retry_held_restore_approvals();
    assert!(signed(&walter), "level: signed");
}

/// F2 with a claim that went stale: once the peer reports a head level
/// with this node, the held restore approval goes through.
#[test]
fn a_restore_held_on_a_claim_the_peer_since_lowered_is_signed() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let far = vec![molt_core::HeightHash { height: 40, hash: "ee".repeat(32) }];
    wire(&mut walter, "petra", 10, WorkspaceEvent::chain_request(41, far));
    register_v2(&mut walter, &b, 7, &"dd".repeat(32), 0);
    let signed = |w: &crate::State| w.chain.pending_sigs.get(&7).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));
    assert!(!signed(&walter), "behind: held");
    let level = walter.known_heads();
    wire(&mut walter, "petra", 11, WorkspaceEvent::chain_request(1, level));
    walter.retry_held_restore_approvals();
    assert!(signed(&walter), "the peer's newer head is level: signed");
}

/// The `MembershipProposed` frame of a v2 card for dora, as petra (the
/// coordinator) sends it, and the change it registers.
pub(crate) fn dora_card_frame(b: &Builder, id: u64) -> (molt_core::WorkspaceEvent, ChainChange) {
    let npk = "dd".repeat(32);
    let consent = consent_v2_for(b, "dora", &npk, &[], 0, &"cc".repeat(32));
    let frame = molt_core::WorkspaceEvent::MembershipProposed {
        id: molt_core::ProposalId(id),
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(npk.clone()),
        relays: Vec::new(),
        consent: Some(consent.clone()),
    };
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(npk),
        relays: Vec::new(),
        consent: Some(consent),
    };
    (frame, change)
}

/// D1 (v0.1.0 acceptance): a bystander that saw the proposer's withdrawal
/// never opens, signs, holds or seals that restore card again - whatever
/// arrives later (a re-served card, a peer's signature, the gate opening,
/// the card aging out).
#[test]
fn a_withdrawn_restore_stays_withdrawn_on_a_bystander() {
    use molt_core::{ProposalId, ProposalState, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    // sorted [dora, petra, walter]: petra mints ids = 2 mod 3
    let id = 8;
    let (frame, change) = dora_card_frame(&b, id);
    let petra_sig = molt_storage::identity_sign(
        b.key("petra"),
        &molt_core::chain::approval_bytes(&b.republic_id, 1, &change),
    );
    let approval = WorkspaceEvent::Approved { id: ProposalId(id), by: "petra".to_string(), height: 1, sig: petra_sig };
    let withdrawn = WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "petra".to_string() };
    let own_sig =
        |w: &crate::State| w.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));

    // the card first (held: dora was heard), then the withdrawal
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    heard(&mut walter, "dora", 10_000 - 10, 10_000);
    wire(&mut walter, "petra", 1, frame.clone());
    assert!(walter.recovery.held_approvals.contains(&id), "held while dora is heard");
    wire(&mut walter, "petra", 2, withdrawn.clone());
    // …then everything that used to be able to reopen it
    wire(&mut walter, "petra", 3, frame.clone());
    wire(&mut walter, "petra", 4, approval);
    heard(&mut walter, "dora", 10_000 - 10, 10_000 + 120);
    walter.retry_held_restore_approvals();
    walter.drain_held_seals();
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0, "never sealed");
    assert!(!own_sig(&walter), "never signed");
    assert_eq!(walter.proposals.get(&id).map(|p| (p.state, p.withdrawn)), Some((ProposalState::Rejected, true)));
    assert!(!walter.chain.proposal_changes.contains_key(&id), "no longer registered");
    assert!(walter.recovery.held_approvals.is_empty() && walter.chain.seal_held.is_empty(), "nothing held");
}

/// D1: [`a_withdrawn_restore_stays_withdrawn_on_a_bystander`] with the
/// withdrawal ahead of the card, and with the card aged out.
#[test]
fn a_withdrawn_restore_stays_withdrawn_in_any_order() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let id = 8;
    let (frame, _) = dora_card_frame(&b, id);
    let withdrawn = molt_core::WorkspaceEvent::Withdrawn { id: molt_core::ProposalId(id), by: "petra".to_string() };
    let own_sig =
        |w: &crate::State| w.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));

    // the withdrawal first, the card after it
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(&mut walter, "petra", 1, withdrawn.clone());
    wire(&mut walter, "petra", 2, frame.clone());
    assert!(walter.proposals.get(&id).is_some_and(|p| p.withdrawn), "the parked withdrawal stands");
    assert!(!own_sig(&walter), "never signed");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0);

    // the withdrawn card aged out with its discussion: a late re-serve
    // must not bring it back as a fresh vote
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    heard(&mut walter, "dora", 10_000 - 10, 10_000);
    wire(&mut walter, "petra", 1, frame.clone());
    wire(&mut walter, "petra", 2, withdrawn);
    walter.retire_decided_cards(u64::MAX, 10_000);
    heard(&mut walter, "dora", 10_000 - 10, 10_000 + 120);
    wire(&mut walter, "petra", 3, frame);
    walter.retry_held_restore_approvals();
    walter.drain_held_seals();
    assert!(!own_sig(&walter), "a retired card is never signed");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0, "…nor sealed");
    assert!(!walter.proposals.contains_key(&id), "…nor reopened");
}

/// A link minted on `coord` for dora: the ticket registered and the link
/// shown, as the inbox task reports it.
fn mint_link_for_dora(coord: &mut crate::State, b: &Builder, ticket: &str) -> String {
    coord.recovery.tickets.insert(ticket.to_string(), "dora".to_string());
    let link = crate::recovery::RecoveryInvite {
        republic: "Chess Club".to_string(),
        member: "dora".to_string(),
        ticket: ticket.to_string(),
        server: "loopback".to_string(),
        queue_id: "ab".repeat(16),
        wrap: "cd".repeat(32),
        republic_id: b.republic_id.clone(),
        handover: None,
        consent_anchor: None,
    }
    .render();
    coord.cmd_net_recover_link_ready("dora".to_string(), link.clone(), None).expect("ack");
    link
}

/// D1b + D2 on the coordinator: a cancelled run withdraws the card and
/// shows its link again (the ticket is live); when the card seals
/// elsewhere anyway, nothing is re-keyed, the operator is told and the
/// old link is dead - a new link restores the seat.
#[test]
fn a_withdrawn_restore_sealed_elsewhere_is_reported_not_rekeyed() {
    use molt_core::ProposalState;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    coord.config.self_cosign = false;
    let ticket = "11".repeat(16);
    let link = mint_link_for_dora(&mut coord, &b, &ticket);
    let npk = "dd".repeat(32);
    let kp_hex = kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp_hex, &b.republic_id, &npk, &[]);
    let consent = consent_v2_for(&b, "dora", &npk, &[], 0, &"cc".repeat(32));
    let id = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, &ticket, &proof, &npk, &[], &consent, "")
        .expect("proposed");
    // what the Ready did: the ticket spent, the link off the notice
    coord.recovery.tickets.remove(&ticket);
    coord.recovery.spent_tickets.insert(ticket.clone());
    coord.clear_link_notice(&ticket);
    assert_eq!(coord.session.notice, "", "a spent link is off the notice");
    let card = coord.chain.proposal_changes.get(&id).cloned().expect("card");

    let attempt = molt_net::invite::recover_attempt_id(&kp_hex);
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.0.21", &attempt, &npk).expect("ack");
    assert!(coord.proposals.get(&id).is_some_and(|p| p.withdrawn), "withdrawn");
    assert!(coord.recovery.tickets.contains_key(&ticket), "the ticket is live again");
    assert_eq!(coord.session.notice, format!("recovery-link:{link}"), "D2: the live link shows again");

    // walter had signed before the withdrawal reached him: his block lands
    let seq = coord.next_seq;
    coord.receive_block(b.seal(1, card, &["walter"]));
    assert_eq!(coord.chain.head.as_ref().expect("head").height, 1, "a sealed block stands");
    assert_eq!(coord.session.notice, "restore-sealed-after-withdrawal:dora");
    assert!(coord.recovery.pending.is_empty() && coord.recovery.mesh_window.is_empty(), "no re-key");
    assert_eq!(coord.next_seq, seq, "nothing recorded: no MlsCommit");
    assert!(!coord.recovery.tickets.contains_key(&ticket), "the old link is dead");
    assert_eq!(
        coord.proposals.get(&id).map(|p| (p.state, p.withdrawn)),
        Some((ProposalState::Applied, false)),
        "the card reads as what the chain says"
    );
    // the seat restores again with a new link
    let fresh = "22".repeat(16);
    coord.recovery.tickets.insert(fresh.clone(), "dora".to_string());
    let npk2 = "ee".repeat(32);
    let kp2 = kp_hex_for(&b, "dora");
    let proof2 = crate::make_seat_proof(b.key("dora"), &fresh, &kp2, &b.republic_id, &npk2, &[]);
    let consent2 = consent_v2_for(&b, "dora", &npk2, &[], 1, &npk);
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp2, &fresh, &proof2, &npk2, &[], &consent2, "")
        .expect("a new link restores the seat");
}

/// A Nostr transport on `st` (the seal pacing and the restore settle are
/// off without one), its presence clock at `now`.
fn on_nostr(st: &mut crate::State, now: u64) {
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    st.presence.clock_override = Some(now);
    // the head moved long ago: no seal pacing round in the way
    st.chain.head_moved_at = 0;
}

/// **F1 (v0.1.1):** a bystander does not sign or seal a consented restore
/// the instant it sees the card. A withdrawal right behind the card - in
/// the same burst, or seconds later - wins; without one the card signs
/// and seals once the settle has passed.
#[test]
fn a_consented_restore_settles_before_a_bystander_signs_or_seals() {
    use molt_core::{ProposalId, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let id = 8;
    let (frame, change) = dora_card_frame(&b, id);
    let petra_sig =
        molt_storage::identity_sign(b.key("petra"), &molt_core::chain::approval_bytes(&b.republic_id, 1, &change));
    let approval = WorkspaceEvent::Approved { id: ProposalId(id), by: "petra".to_string(), height: 1, sig: petra_sig };
    let withdrawn = WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "petra".to_string() };
    let own_sig =
        |w: &crate::State| w.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));
    let height = |w: &crate::State| w.chain.head.as_ref().expect("head").height;
    let settle = super::membership::RESTORE_SETTLE_SECS;

    // the withdrawal in the same burst as the card
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame.clone());
    wire(&mut walter, "petra", 2, approval.clone());
    assert!(!own_sig(&walter), "not signed on sight");
    assert_eq!(height(&walter), 0, "not sealed on sight");
    wire(&mut walter, "petra", 3, withdrawn.clone());
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(!own_sig(&walter) && height(&walter) == 0, "the withdrawal won");

    // the withdrawal seconds behind the card
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame.clone());
    wire(&mut walter, "petra", 2, approval.clone());
    walter.presence.clock_override = Some(10_000 + settle - 1);
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(!own_sig(&walter) && height(&walter) == 0, "still settling");
    wire(&mut walter, "petra", 3, withdrawn);
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(!own_sig(&walter) && height(&walter) == 0, "the withdrawal won");

    // no withdrawal: the settle ends on a delivery tick
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame);
    wire(&mut walter, "petra", 2, approval);
    walter.presence.clock_override = Some(10_000 + settle);
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(height(&walter), 1, "sealed after the settle");
    let sealed = walter.chain.blocks.last().expect("block");
    assert!(sealed.sigs.iter().any(|a| a.member == "walter"), "signed after the settle");
    verify_chain(&walter.chain.blocks).expect("verifies");
}

/// **G2:** the coordinator's withdrawal may sit in a gap of its stream (a
/// later frame of the coordinator arrived, the withdrawal did not yet): the
/// settle keeps waiting while that stream is held, so the withdrawal still
/// wins after the 5 s.
#[test]
fn a_restore_keeps_settling_while_the_coordinators_stream_has_a_gap() {
    use molt_core::{EventEnvelope, ProposalId, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let id = 8;
    let (frame, change) = dora_card_frame(&b, id);
    let petra_sig =
        molt_storage::identity_sign(b.key("petra"), &molt_core::chain::approval_bytes(&b.republic_id, 1, &change));
    let approval = WorkspaceEvent::Approved { id: ProposalId(id), by: "petra".to_string(), height: 1, sig: petra_sig };
    let env = |seq: u64, prev: u64, body: WorkspaceEvent| EventEnvelope {
        seq,
        ts: 1_751_000_000 + seq,
        by: "petra".to_string(),
        body,
        prev_seq: prev,
    };
    let own_sig =
        |w: &crate::State| w.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));
    let settle = super::membership::RESTORE_SETTLE_SECS;
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    on_nostr(&mut walter, 10_000);
    let deliver = |w: &mut crate::State, e: EventEnvelope| {
        w.cmd_net_delivered("petra".to_string(), e, None).expect("delivered");
    };
    deliver(&mut walter, env(1, 0, frame));
    deliver(&mut walter, env(2, 1, approval));
    // seq 3 (the withdrawal) is in flight; seq 4 already here
    deliver(&mut walter, env(4, 3, WorkspaceEvent::chain_request(1, Vec::new())));
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(!own_sig(&walter), "no signature while the coordinator's stream has a gap");
    deliver(&mut walter, env(3, 2, WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "petra".to_string() }));
    walter.presence.clock_override = Some(10_000 + settle + 2);
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(!own_sig(&walter), "the withdrawal won");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0);
}

/// The coordinator side of a dora restore: a minted ticket, a proposed v2
/// card; returns `(id, ticket, anchor, key package)`.
fn propose_dora(coord: &mut crate::State, b: &Builder) -> (u64, String, String, String) {
    let ticket = "11".repeat(16);
    mint_link_for_dora(coord, b, &ticket);
    let npk = "dd".repeat(32);
    let kp_hex = kp_hex_for(b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp_hex, &b.republic_id, &npk, &[]);
    let consent = consent_v2_for(b, "dora", &npk, &[], 0, &"cc".repeat(32));
    let id = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, &ticket, &proof, &npk, &[], &consent, "")
        .expect("proposed");
    // what the Ready did
    coord.recovery.tickets.remove(&ticket);
    coord.recovery.spent_tickets.insert(ticket.clone());
    (id, ticket, npk, kp_hex)
}

/// **G6:** a re-key that never happened is not remembered as one - a bad
/// KeyPackage, or no group to re-key - so a later failure of that run is
/// not reported as `restore-abandoned`.
#[test]
fn a_failed_rekey_is_not_remembered_as_a_rekeyed_run() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    for kp in ["zz", "beef"] {
        let mut coord = genesis_seat("petra", &b, b.blocks.clone());
        on_nostr(&mut coord, 10_000);
        let _ = propose_dora(&mut coord, &b);
        coord.recovery.pending.get_mut("dora").expect("pending").key_package = kp.to_string();
        coord.coordinator_rekey("dora", 1);
        assert!(coord.recovery.rekeyed.is_empty(), "kp {kp}: no re-key, no record");
    }
}

/// **F1 on the coordinator:** its own co-signature plus the consent can
/// seal at once in 2-of-3; the settle holds that seal too, so a cancel
/// right after Ready withdraws the card instead.
#[test]
fn a_cancel_right_after_ready_withdraws_before_the_coordinator_seals() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    coord.config.self_cosign = true;
    on_nostr(&mut coord, 10_000);
    let (id, ticket, npk, kp_hex) = propose_dora(&mut coord, &b);
    assert_eq!(coord.chain.head.as_ref().expect("head").height, 0, "settling, not sealed");

    coord.presence.clock_override = Some(10_001);
    let attempt = molt_net::invite::recover_attempt_id(&kp_hex);
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.0.21", &attempt, &npk).expect("ack");
    assert!(coord.proposals.get(&id).is_some_and(|p| p.withdrawn), "withdrawn");
    coord.presence.clock_override = Some(10_000 + super::membership::RESTORE_SETTLE_SECS + 1);
    coord.cmd_net_delivery_tick().expect("tick");
    assert_eq!(coord.chain.head.as_ref().expect("head").height, 0, "nothing sealed");
    assert!(coord.recovery.tickets.contains_key(&ticket), "the ticket is live again");
}

/// **F2 (v0.1.1):** a run cancelled after its block sealed and the group
/// re-keyed for it is reported on the coordinator, not only logged; the
/// seat is not "heard", so a new link mints and restores it. Another
/// run's frame, or one after the seat was heard again, reports nothing.
#[test]
fn a_run_abandoned_after_its_rekey_is_reported_and_a_new_link_restores_it() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    coord.config.self_cosign = false;
    let (id, _ticket, npk, kp_hex) = propose_dora(&mut coord, &b);
    let card = coord.chain.proposal_changes.get(&id).cloned().expect("card");
    let run = coord.recovery.pending.get("dora").cloned().expect("pending");
    coord.receive_block(b.seal(1, card, &["walter"]));
    assert_eq!(coord.chain.head.as_ref().expect("head").height, 1, "sealed");
    assert!(coord.recovery.pending.is_empty(), "the re-key consumed the run");
    // this harness has no group to re-key: record what a real re-key does
    coord.note_rekeyed_run("dora", &run);
    coord.session.notice.clear();

    let other = molt_net::invite::recover_attempt_id(&kp_hex_for(&b, "dora"));
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.0.21", &other, &npk).expect("ack");
    assert_eq!(coord.session.notice, "", "another run reports nothing");

    let attempt = molt_net::invite::recover_attempt_id(&kp_hex);
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.0.21", &attempt, &npk).expect("ack");
    assert_eq!(coord.session.notice, "restore-abandoned:dora");
    coord.session.notice.clear();
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.0.21", &attempt, &npk).expect("ack");
    assert_eq!(coord.session.notice, "", "reported once");

    // the seat is not heard: a new link mints and restores it
    assert_eq!(coord.restore_gate("dora"), None, "no `seat still active`");
    let fresh = "22".repeat(16);
    coord.recovery.tickets.insert(fresh.clone(), "dora".to_string());
    let npk2 = "ee".repeat(32);
    let kp2 = kp_hex_for(&b, "dora");
    let proof2 = crate::make_seat_proof(b.key("dora"), &fresh, &kp2, &b.republic_id, &npk2, &[]);
    let consent2 = consent_v2_for(&b, "dora", &npk2, &[], 1, &npk);
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp2, &fresh, &proof2, &npk2, &[], &consent2, "")
        .expect("a new link restores the seat");
}

/// F2: a withdrawal that arrives after the restored seat was heard from
/// its new leaf is a stale run's - nothing to report.
#[test]
fn a_late_withdrawal_after_the_seat_came_back_reports_nothing() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = genesis_seat("petra", &b, b.blocks.clone());
    coord.config.self_cosign = false;
    coord.presence.clock_override = Some(10_000);
    let (id, _ticket, npk, kp_hex) = propose_dora(&mut coord, &b);
    let card = coord.chain.proposal_changes.get(&id).cloned().expect("card");
    coord.receive_block(b.seal(1, card, &["walter"]));
    coord.session.notice.clear();
    coord.presence.clock_override = Some(10_010);
    coord.note_frame_heard("dora", 10_005);
    let attempt = molt_net::invite::recover_attempt_id(&kp_hex);
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.0.21", &attempt, &npk).expect("ack");
    assert_eq!(coord.session.notice, "", "the seat is back");
}

/// **F1 under the lock:** a seat does not accept a `Restored` value before
/// its settle has passed - a withdrawal right behind the card wins there
/// too; without one it accepts once the settle has passed.
#[test]
fn under_the_lock_a_restore_is_accepted_only_after_its_settle() {
    use molt_core::{ProposalId, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let id = 8;
    let (frame, change) = dora_card_frame(&b, id);
    let settle = super::membership::RESTORE_SETTLE_SECS;
    let accepted =
        |w: &crate::State| w.chain.lock.outbox.iter().any(|e| matches!(e.body, WorkspaceEvent::LockAccepted { .. }));
    // petra's ballot round = seq: a retrying leader always climbs
    let accept = |w: &mut crate::State, seq: u64| {
        let slot = w.lock_slot().expect("slot");
        let value = w.lock_value(1, &change).expect("a value");
        wire(
            w,
            "petra",
            seq,
            WorkspaceEvent::LockAccept {
                height: 1,
                base: slot.base,
                round: 10 * seq,
                digest: value.digest,
                need: u64::try_from(value.need).expect("small"),
                id: ProposalId(id),
                change: Some(change.clone()),
                forced: false,
                evidence: Vec::new(),
            },
        );
    };
    let fresh = || {
        let mut walter = chain_signer("walter", &b, b.blocks.clone());
        walter.chain.lock.enabled_override = Some(true);
        walter.lock_force(true);
        on_nostr(&mut walter, 10_000);
        walter
    };

    // a withdrawal seconds behind the card: never accepted
    let mut walter = fresh();
    wire(&mut walter, "petra", 1, frame.clone());
    accept(&mut walter, 2);
    assert!(!accepted(&walter), "not accepted on sight");
    wire(&mut walter, "petra", 3, WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "petra".to_string() });
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    accept(&mut walter, 4);
    assert!(!accepted(&walter), "the withdrawal won");

    // no withdrawal: accepted once the settle has passed
    let mut walter = fresh();
    wire(&mut walter, "petra", 1, frame);
    accept(&mut walter, 2);
    assert!(!accepted(&walter), "still settling");
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    accept(&mut walter, 3);
    assert!(accepted(&walter), "accepted after the settle");
}

/// Review R1: a restore CHOSEN under the lock seals even when its card is
/// withdrawn after the choice - the quorum decided; the settle belongs at
/// acceptance. Held, every later leader would be forced to it for good.
#[test]
fn a_chosen_restore_seals_after_its_withdrawal() {
    use molt_core::{ProposalId, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let id = 8;
    let (frame, change) = dora_card_frame(&b, id);
    let settle = super::membership::RESTORE_SETTLE_SECS;
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.chain.lock.enabled_override = Some(true);
    walter.lock_force(true);
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame);
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    let slot = walter.lock_slot().expect("slot");
    let value = walter.lock_value(1, &change).expect("a value");
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::LockAccept {
            height: 1,
            base: slot.base,
            round: 20,
            digest: value.digest,
            need: u64::try_from(value.need).expect("small"),
            id: ProposalId(id),
            change: Some(change.clone()),
            forced: false,
            evidence: Vec::new(),
        },
    );
    assert!(
        walter.chain.lock.outbox.iter().any(|e| matches!(e.body, WorkspaceEvent::LockAccepted { .. })),
        "walter accepted"
    );
    // the leader's own acceptance: both survivors, the value is chosen
    let base = walter.lock_slot().expect("slot").base;
    let sig = molt_storage::identity_sign(b.key("petra"), &molt_core::chain::approval_bytes(&b.republic_id, 1, &change));
    let digest = walter.lock_value(1, &change).expect("value").digest;
    wire(&mut walter, "petra", 3, WorkspaceEvent::LockAccepted { height: 1, base, round: 20, leader: "petra".into(), digest, sig });
    wire(&mut walter, "petra", 4, WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "petra".to_string() });
    let grace = walter.lock_grace();
    for t in [grace + 1, grace + settle + 2, 2 * grace + 2 * settle + 3] {
        walter.presence.clock_override = Some(10_000 + settle + 1 + t);
        walter.cmd_net_delivery_tick().expect("tick");
    }
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(1), "the chosen restore sealed");
}

/// Review T4: a reordered older declaration does not overwrite newer
/// capabilities - stamped by the sender's clock, and an unstamped one
/// (an older build's) after a stamped one only once a repeat period
/// passed (a real downgrade repeats, a stale frame does not).
#[test]
fn a_reordered_older_declaration_keeps_the_newer_capabilities() {
    let cap = molt_core::chain::CHAIN_LOCK_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    petra.presence.clock_override = Some(1_000);
    let decl = |st: &mut crate::State, caps: &[&str], at: u64| {
        st.cmd_net_mirror_decl(&"walter".to_string(), false, 0, 0, caps.iter().map(|c| (*c).to_string()).collect(), at, "")
            .expect("declaration");
    };
    let known = |st: &crate::State| st.active.as_ref().expect("active").prefs.seat_caps.get("walter").cloned();
    decl(&mut petra, &[cap], 200);
    decl(&mut petra, &[], 100);
    assert_eq!(known(&petra), Some(vec![cap.to_string()]), "an older stamp does not win");
    decl(&mut petra, &[], 0);
    assert_eq!(known(&petra), Some(vec![cap.to_string()]), "an unstamped frame right after is stale");
    petra.presence.clock_override = Some(1_000 + 6 * 3_600);
    decl(&mut petra, &[], 0);
    assert_eq!(known(&petra), Some(Vec::new()), "a repeated downgrade is taken");
}

/// D3: a restored seat's new device stamps its declarations with its own
/// clock; the new incarnation resets the order, so a clock behind the old
/// device's does not get its capabilities ignored.
#[test]
fn a_new_incarnation_resets_the_declaration_order() {
    let cap = molt_core::chain::CHAIN_LOCK_CAP;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    let decl = |st: &mut crate::State, caps: &[&str], at: u64| {
        st.cmd_net_mirror_decl(&"walter".to_string(), false, 0, 0, caps.iter().map(|c| (*c).to_string()).collect(), at, "")
            .expect("declaration");
    };
    decl(&mut petra, &[], 200);
    petra.reset_peer_accept_window(&"walter".to_string());
    decl(&mut petra, &[cap], 50);
    let known = petra.active.as_ref().expect("active").prefs.seat_caps.get("walter").cloned();
    assert_eq!(known, Some(vec![cap.to_string()]), "the new device's first declaration counts");
}

/// M3: a restore the lock chose seals even while the restored seat's OLD
/// device is heard again - the seal never gates (R1's principle). With
/// the still-active gate at its default, it held every seal and pinned
/// the height while the old device ran.
#[test]
fn a_chosen_restore_seals_while_the_old_device_is_heard() {
    use molt_core::{ProposalId, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let id = 8;
    let (frame, change) = dora_card_frame(&b, id);
    let settle = super::membership::RESTORE_SETTLE_SECS;
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.chain.lock.enabled_override = Some(true);
    walter.lock_force(true);
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame);
    walter.presence.clock_override = Some(10_000 + settle + 1);
    walter.cmd_net_delivery_tick().expect("tick");
    let slot = walter.lock_slot().expect("slot");
    let value = walter.lock_value(1, &change).expect("a value");
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::LockAccept {
            height: 1,
            base: slot.base.clone(),
            round: 20,
            digest: value.digest.clone(),
            need: u64::try_from(value.need).expect("small"),
            id: ProposalId(id),
            change: Some(change.clone()),
            forced: false,
            evidence: Vec::new(),
        },
    );
    assert!(walter.chain.lock.outbox.iter().any(|e| matches!(e.body, WorkspaceEvent::LockAccepted { .. })), "walter accepted");
    // the chosen value; then dora's old device speaks again
    let now = 10_000 + settle + 2;
    walter.recovery.frame_heard.insert("dora".to_string(), now);
    let sig = molt_storage::identity_sign(b.key("petra"), &molt_core::chain::approval_bytes(&b.republic_id, 1, &change));
    wire(&mut walter, "petra", 3, WorkspaceEvent::LockAccepted { height: 1, base: slot.base, round: 20, leader: "petra".into(), digest: value.digest, sig });
    let grace = walter.lock_grace();
    for t in [grace + 1, 2 * grace + 2] {
        walter.presence.clock_override = Some(now + t);
        walter.recovery.frame_heard.insert("dora".to_string(), now + t);
        walter.cmd_net_delivery_tick().expect("tick");
    }
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(1), "the chosen restore sealed");
}

/// Item 7: a restore that seals while the mode runs does not welcome a
/// device whose build lacks it (it would sign freely beside the lock):
/// the coordinator keeps the re-key back, tells the rejoiner and says so;
/// a device that runs the mode is re-keyed as ever.
#[test]
fn a_restore_under_the_mode_does_not_welcome_a_device_without_it() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    for capable in [false, true] {
        let b = Builder::new(&["petra", "walter", "dora"], 2);
        let (_, change) = dora_card_frame(&b, 8);
        let mut coord = chain_signer("petra", &b, b.blocks.clone());
        coord.chain.lock.enabled_override = Some(true);
        coord.lock_force(true);
        coord.recovery.pending.insert(
            "dora".to_string(),
            PendingRecovery {
                key_package: "beef".to_string(),
                reply: String::new(),
                card: change.clone(),
                ticket: "t".to_string(),
                sealed: None,
                held_since: None,
                started: 0,
            },
        );
        let caps = if capable { vec![molt_core::chain::CHAIN_LOCK_CAP.to_string()] } else { Vec::new() };
        coord.recovery.rejoiner_caps.push_back((molt_net::invite::recover_attempt_id("beef"), caps));
        let block = b.seal(1, change, &["petra", "walter"]);
        coord.receive_block(block);
        assert_eq!(coord.chain.head.as_ref().map(|h| h.height), Some(1), "capable={capable}: the restore sealed");
        assert!(!coord.recovery.pending.contains_key("dora"));
        assert_eq!(coord.session.notice == "restore-unwelcomed:dora", !capable, "capable={capable}: {}", coord.session.notice);
    }
}

/// Item 7 for task marks (robo-scrum D1): once marks are live here, or
/// every other seat runs a build with them, a device without the
/// capability is not welcomed - it would never ack a mark owed to it.
#[test]
fn a_restore_once_marks_are_live_does_not_welcome_a_device_without_them() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let cap = molt_core::board_marks::TASK_MARKS_CAP;
    let cases = [(false, false, false, true), (true, false, false, false), (false, true, false, false), (true, true, true, true)];
    for (live, announced, capable, welcomed) in cases {
        let b = Builder::new(&["petra", "walter", "dora"], 2);
        let (_, change) = dora_card_frame(&b, 8);
        let mut coord = chain_signer("petra", &b, b.blocks.clone());
        let (mut stored, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &["petra", "walter", "dora"]);
        coord.active = stored.active.take();
        coord.next_seq = stored.next_seq;
        coord.marks_live = live;
        if announced {
            coord.cmd_net_mirror_decl(&"walter".to_string(), true, 0, 1_700_000_000, vec![cap.to_string()], 0, "").expect("declared");
        }
        coord.recovery.pending.insert(
            "dora".to_string(),
            PendingRecovery {
                key_package: "beef".to_string(),
                reply: String::new(),
                card: change.clone(),
                ticket: "t".to_string(),
                sealed: None,
                held_since: None,
                started: 0,
            },
        );
        let caps = if capable { vec![cap.to_string()] } else { Vec::new() };
        coord.recovery.rejoiner_caps.push_back((molt_net::invite::recover_attempt_id("beef"), caps));
        coord.receive_block(b.seal(1, change, &["petra", "walter"]));
        assert_eq!(coord.chain.head.as_ref().map(|h| h.height), Some(1), "live={live}: the restore sealed");
        assert_eq!(
            coord.session.notice != "restore-unwelcomed:dora",
            welcomed,
            "live={live} announced={announced} capable={capable}: {}",
            coord.session.notice
        );
    }
}

/// The same rule where a newer run takes a sealed restore over (C.7).
#[test]
fn a_take_over_run_without_task_marks_is_refused_once_marks_are_live() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    for capable in [false, true] {
        let mut b = Builder::new(&["petra", "walter", "dora"], 2);
        let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
        coord.marks_live = true;
        coord.session.notice.clear();
        let old = coord.recovery.relinkable.get("dora").expect("open to a newer run").attempt.clone();
        let fresh = molt_net::MlsMember::new(b.key("dora"), "dora").expect("dora");
        let kp = hex::encode(fresh.key_package().expect("kp"));
        let ticket = "11".repeat(16);
        let mut run = take_over_run(&b, &card, &kp);
        run.seat_proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp, &b.republic_id, &run.new_nostr_pk, &[]);
        let caps = if capable { vec![molt_core::board_marks::TASK_MARKS_CAP.to_string()] } else { Vec::new() };
        coord.relink_request(&ticket, run, "", (old, 0), caps);
        assert_eq!(
            coord.session.notice.starts_with("recover-refused:dora:"),
            !capable,
            "capable={capable}: {}",
            coord.session.notice
        );
    }
}

/// And without the Consulate or Diplomacy once the republic enabled it.
#[test]
fn a_take_over_run_without_an_enabled_surface_is_refused() {
    use molt_core::chain::{CONSULATE_CAP, CONSULATE_FEATURE};
    use molt_core::diplomacy::{DIPLOMACY_CAP, DIPLOMACY_FEATURE};
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let cases = [(CONSULATE_FEATURE, CONSULATE_CAP), (DIPLOMACY_FEATURE, DIPLOMACY_CAP)];
    for ((feature, cap), capable) in cases.into_iter().flat_map(|c| [(c, false), (c, true)]) {
        let mut b = Builder::new(&["petra", "walter", "dora"], 2);
        let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
        let vote = serde_json::json!({ "op": "set_features", "value": feature });
        coord.chain.applied.entry(molt_core::Surface::Organization).or_default().push((Some(99), vote));
        assert!(coord.effective_features().iter().any(|f| f == feature));
        coord.session.notice.clear();
        let old = coord.recovery.relinkable.get("dora").expect("open to a newer run").attempt.clone();
        let fresh = molt_net::MlsMember::new(b.key("dora"), "dora").expect("dora");
        let kp = hex::encode(fresh.key_package().expect("kp"));
        let ticket = "11".repeat(16);
        let mut run = take_over_run(&b, &card, &kp);
        run.seat_proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp, &b.republic_id, &run.new_nostr_pk, &[]);
        let caps = if capable { vec![cap.to_string(), molt_core::ext_store::EXT_FILES_CAP.to_string()] } else { Vec::new() };
        coord.relink_request(&ticket, run, "", (old, 0), caps);
        assert_eq!(coord.session.notice.starts_with("recover-refused:dora:"), !capable, "{feature} {}", coord.session.notice);
    }
}

/// Whether records with files are here is not known before the store is open:
/// until then a device has to read them.
#[test]
fn a_take_over_run_that_reads_no_files_is_refused() {
    use molt_core::chain::{CONSULATE_CAP, CONSULATE_FEATURE};
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    for capable in [false, true] {
        let mut b = Builder::new(&["petra", "walter", "dora"], 2);
        let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
        let vote = serde_json::json!({ "op": "set_features", "value": CONSULATE_FEATURE });
        coord.chain.applied.entry(molt_core::Surface::Organization).or_default().push((Some(99), vote));
        coord.session.notice.clear();
        let old = coord.recovery.relinkable.get("dora").expect("open to a newer run").attempt.clone();
        let fresh = molt_net::MlsMember::new(b.key("dora"), "dora").expect("dora");
        let kp = hex::encode(fresh.key_package().expect("kp"));
        let ticket = "11".repeat(16);
        let mut run = take_over_run(&b, &card, &kp);
        run.seat_proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp, &b.republic_id, &run.new_nostr_pk, &[]);
        let files = capable.then_some(molt_core::ext_store::EXT_FILES_CAP);
        let caps = [CONSULATE_CAP].into_iter().chain(files).map(String::from).collect();
        coord.relink_request(&ticket, run, "", (old, 0), caps);
        assert_eq!(coord.session.notice.starts_with("recover-refused:dora:"), !capable, "{}", coord.session.notice);
    }
}

/// A take-over without a valid seat proof leaves the seat's books as they
/// were: no run seen, no capabilities, no start stamp.
#[test]
fn an_unproven_take_over_leaves_no_trace_of_its_run() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
    let old = coord.recovery.relinkable.get("dora").expect("open to a newer run").attempt.clone();
    let ticket = "11".repeat(16);
    let caps = coord.recovery.rejoiner_caps.clone();
    let mut run = take_over_run(&b, &card, "beef");
    run.seat_proof = crate::make_seat_proof(b.key("walter"), &ticket, "beef", &b.republic_id, &run.new_nostr_pk, &[]);
    let attempt = run.attempt.clone();
    coord.relink_request(&ticket, run, "", (old, 0), vec!["cap".to_string()]);
    assert!(!coord.recovery.attempts.was_seen(&ticket, &attempt));
    assert_eq!(coord.recovery.rejoiner_caps, caps);
    assert!(coord.recovery.run_started.iter().all(|(a, _)| *a != attempt));
}

/// Item 7: the enabling vote waits while a restore card is open - the
/// card's device may run a build without the mode.
#[test]
fn an_open_restore_holds_the_enabling_vote() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (frame, _) = dora_card_frame(&b, 8);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.lock_force(true);
    walter.chain.lock.caps_override = Some(true);
    assert_eq!(walter.lock_not_capable(), None);
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame);
    assert!(walter.chain.proposal_changes.contains_key(&8), "the card is open");
    assert_eq!(walter.lock_not_capable().as_deref(), Some(super::lock_wire::LOCK_RESTORE_PENDING));
}

/// The same hold for `block-v2` and the rank: the open card's device may
/// run a build without them, and only its coordinator saw its request.
#[test]
fn an_open_restore_holds_the_block_v2_and_rank_votes() {
    use molt_core::chain::{BLOCK_V2_FEATURE, RANK_FEATURE};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let seats = ["petra", "walter", "dora"];
    for (features, key) in [(&[][..], BLOCK_V2_FEATURE), (&[BLOCK_V2_FEATURE][..], RANK_FEATURE)] {
        let b = Builder::new_with_features(&seats, 2, features, false);
        let (frame, _) = dora_card_frame(&b, 8);
        let mut walter = chain_signer("walter", &b, b.blocks.clone());
        walter.chain.block_v2_caps_override = Some(true);
        walter.chain.rank_caps_override = Some(true);
        on_nostr(&mut walter, 10_000);
        wire(&mut walter, "petra", 1, frame);
        assert!(walter.chain.proposal_changes.contains_key(&8), "the card is open");
        let mut set = walter.effective_features();
        set.push(key.to_string());
        let vote = json!({ "op": "set_features", "value": set.join(" ") });
        let refused = walter.cmd_propose(Surface::Organization, vote);
        assert!(
            matches!(&refused, Err(molt_core::MoltError::BadPayload(why)) if why == super::RESTORE_OPEN),
            "{key}: {refused:?}"
        );
    }
}

/// Re-review 3: a `Restored` change with no card record behind it (none
/// anyone could see or decline) does not hold the enabling votes.
#[test]
fn an_orphaned_restore_change_holds_no_vote() {
    use molt_core::chain::BLOCK_V2_FEATURE;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&["petra", "walter", "dora"], 2, &[BLOCK_V2_FEATURE], false);
    let (frame, _) = dora_card_frame(&b, 8);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.chain.rank_caps_override = Some(true);
    walter.chain.lock.caps_override = Some(true);
    walter.lock_force(true);
    on_nostr(&mut walter, 10_000);
    wire(&mut walter, "petra", 1, frame);
    assert_eq!(walter.rank_not_ready().as_deref(), Some(super::RESTORE_OPEN));
    walter.proposals.remove(&8);
    assert!(walter.chain.proposal_changes.contains_key(&8));
    assert_eq!(walter.rank_not_ready(), None);
    assert_eq!(walter.lock_not_capable(), None);
}

/// A restore that seals into a chain running `block-v2`, the rank or the hold does
/// not welcome a device without it; a welcomed device's gate
/// capabilities become the seat's, its other announced ones stay.
#[test]
fn a_restore_does_not_welcome_a_device_behind_the_chain() {
    use molt_core::chain::{BLOCK_V2_CAP, BLOCK_V2_FEATURE, RANK_CAP, RANK_FEATURE, RESTORE_CONSENT_V2_CAP};
    use molt_core::chain::{CONSULATE_CAP, CONSULATE_FEATURE, FINAL_HOLD_CAP, FINAL_HOLD_FEATURE};
    use molt_core::ext_store::EXT_FILES_CAP;
    use molt_core::diplomacy::{DIPLOMACY_CAP, DIPLOMACY_FEATURE};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let seats = ["petra", "walter", "dora"];
    let cases: [(Option<&str>, &[&str], bool); 10] = [
        (None, &[], false),
        (None, &[BLOCK_V2_CAP], true),
        (Some(RANK_FEATURE), &[BLOCK_V2_CAP], false),
        (Some(RANK_FEATURE), &[BLOCK_V2_CAP, RANK_CAP], true),
        (Some(FINAL_HOLD_FEATURE), &[BLOCK_V2_CAP, RANK_CAP], false),
        (Some(FINAL_HOLD_FEATURE), &[BLOCK_V2_CAP, FINAL_HOLD_CAP], true),
        (Some(CONSULATE_FEATURE), &[BLOCK_V2_CAP, FINAL_HOLD_CAP], false),
        (Some(CONSULATE_FEATURE), &[BLOCK_V2_CAP, CONSULATE_CAP, EXT_FILES_CAP], true),
        (Some(DIPLOMACY_FEATURE), &[BLOCK_V2_CAP, CONSULATE_CAP], false),
        (Some(DIPLOMACY_FEATURE), &[BLOCK_V2_CAP, DIPLOMACY_CAP, EXT_FILES_CAP], true),
    ];
    for (voted, caps, welcomed) in cases {
        let mut b = Builder::new_with_features(&seats, 2, &[BLOCK_V2_FEATURE], false);
        if let Some(key) = voted {
            b.commit_org(1, "set_features", key, &["petra", "walter"]);
        }
        let features = voted.unwrap_or(BLOCK_V2_FEATURE);
        let (_, change) = dora_card_frame(&b, 8);
        let (mut coord, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "petra", &seats);
        let before = vec![RESTORE_CONSENT_V2_CAP.to_string(), molt_core::chain::CHAIN_LOCK_CAP.to_string()];
        coord.active.as_mut().expect("active").prefs.seat_caps.insert("dora".to_string(), before);
        coord.recovery.pending.insert(
            "dora".to_string(),
            PendingRecovery {
                key_package: "beef".to_string(),
                reply: String::new(),
                card: change.clone(),
                ticket: "t".to_string(),
                sealed: None,
                held_since: None,
                started: 0,
            },
        );
        let caps: Vec<String> = caps.iter().map(|c| c.to_string()).collect();
        coord.recovery.rejoiner_caps.push_back((molt_net::invite::recover_attempt_id("beef"), caps.clone()));
        // a Welcome still owed to the seat's earlier device
        let earlier = coord.working_nostr_pk("dora");
        coord.recovery.rekey_welcomes.push(molt_core::PendingRekeyWelcome {
            member: "dora".to_string(),
            to: earlier,
            from: "ee".repeat(32),
            height: 1,
            commit: vec![1],
            stamp: 0,
            welcome: vec![2],
            link_relays: Vec::new(),
            founded_ts: 0,
            block_v2: true,
            rekeyed: Vec::new(),
            held: false,
        });
        let height = b.blocks.last().map_or(0, |x| x.height) + 1;
        coord.receive_block(b.seal(height, change, &["petra", "walter"]));
        assert_eq!(coord.chain.head.as_ref().map(|h| h.height), Some(height), "{features:?}: the restore sealed");
        let notice = coord.session.notice.clone();
        assert_eq!(notice == "restore-unwelcomed:dora", !welcomed, "{features:?} {caps:?}: {notice}");
        // the old device's gate caps are gone; a welcomed one's stand
        let held = coord.active.as_ref().expect("active").prefs.seat_caps.get("dora").cloned();
        let mut want = vec![RESTORE_CONSENT_V2_CAP.to_string()];
        if welcomed {
            // the prefs keep only what this build announces itself
            let ours = crate::net::mirror::own_caps(true);
            want.extend(caps.iter().filter(|c| ours.contains(c)).cloned());
        }
        want.sort();
        assert_eq!(held, Some(want), "{features:?} {caps:?}");
        if !welcomed {
            // no re-key for the refused device, and nothing owed is left behind
            assert!(!coord.recovery.pending.contains_key("dora"));
            assert!(coord.recovery.rekey_welcomes.is_empty(), "{features:?}: {:?}", coord.recovery.rekey_welcomes);
        }
        let heard = coord.seat_announced("dora", BLOCK_V2_CAP);
        assert_eq!(heard, welcomed.then_some(true), "{features:?} {caps:?}");
    }
}

/// Re-review 3: every seat that applies a `Restored` block forgets what
/// the seat's previous device declared; the new device's declaration
/// restores it, and a re-apply of the same block does not wipe it again.
#[test]
fn a_restored_seat_has_not_announced_until_its_new_device_declares() {
    use molt_core::chain::{BLOCK_V2_CAP, BLOCK_V2_FEATURE, CHAIN_LOCK_CAP, RANK_CAP, RESTORE_CONSENT_V2_CAP};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let seats = ["petra", "walter", "dora"];
    let b = Builder::new_with_features(&seats, 2, &[BLOCK_V2_FEATURE], false);
    let (_, change) = dora_card_frame(&b, 8);
    let (mut walter, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "walter", &seats);
    let all: Vec<String> = [BLOCK_V2_CAP, CHAIN_LOCK_CAP, RANK_CAP, RESTORE_CONSENT_V2_CAP].iter().map(|c| c.to_string()).collect();
    for m in ["petra", "dora"] {
        walter.active.as_mut().expect("active").prefs.seat_caps.insert(m.to_string(), all.clone());
    }
    assert_eq!(walter.rank_not_ready(), None);
    let height = b.blocks.last().map_or(0, |x| x.height) + 1;
    let block = b.seal(height, change, &["petra", "walter"]);
    walter.receive_block(block.clone());
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(height), "the restore sealed");
    assert_eq!(walter.rank_not_ready().as_deref(), Some("dora has not announced"));
    // after a restart the mark is gone: other words, the same refusal
    let mut restarted = walter.files.caps_forgotten.clone();
    walter.files.caps_forgotten.clear();
    assert_eq!(walter.rank_not_ready().as_deref(), Some("dora runs an older build"));
    std::mem::swap(&mut walter.files.caps_forgotten, &mut restarted);
    // the consent capability is the last announcement's (§7e): v2 links go on
    assert!(walter.consent_anchor_for("dora").is_some());
    // R2: the forgotten seat is asked to declare at once
    assert!(walter.seats_without_caps().contains(&"dora".to_string()));
    // R1: before its re-key merged here, a declaration is the old device's
    let dora = "dora".to_string();
    walter.cmd_net_mirror_decl(&dora, false, 0, 1, all.clone(), 100, "").expect("old declaration");
    assert_eq!(walter.rank_not_ready().as_deref(), Some("dora has not announced"), "the old device is not heard");
    walter.note_rekey_merged("dora");
    walter.cmd_net_mirror_decl(&dora, false, 0, 1, all.clone(), 200, "").expect("declaration");
    assert_eq!(walter.rank_not_ready(), None, "the new device declared");
    assert!(!walter.seats_without_caps().contains(&dora));
    walter.after_block_applied(&block);
    assert_eq!(walter.rank_not_ready(), None, "a re-apply keeps the declaration");
}

/// Explorer (3): a seat's old device never accepts its own restore, also
/// when it arrives forced with two real acceptances behind it.
#[test]
fn a_seat_never_accepts_its_own_restore_even_forced() {
    use molt_core::{ProposalId, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (_, change) = dora_card_frame(&b, 8);
    let mut dora = chain_signer("dora", &b, b.blocks.clone());
    dora.chain.lock.enabled_override = Some(true);
    dora.lock_force(true);
    on_nostr(&mut dora, 10_000);
    let slot = dora.lock_slot().expect("slot");
    let value = dora.lock_value(1, &change).expect("value");
    let ev = |m: &str| molt_core::chain::LockEvidence {
        member: m.into(),
        sig: molt_storage::identity_sign(b.key(m), &molt_core::chain::approval_bytes(&b.republic_id, 1, &change)),
    };
    dora.chain.lock.outbox.clear();
    wire(
        &mut dora,
        "petra",
        1,
        WorkspaceEvent::LockAccept {
            height: 1,
            base: slot.base,
            round: 9,
            digest: value.digest,
            need: 2,
            id: ProposalId(8),
            change: Some(change.clone()),
            forced: true,
            evidence: vec![ev("petra"), ev("walter")],
        },
    );
    assert!(
        !dora.chain.lock.outbox.iter().any(|e| matches!(e.body, WorkspaceEvent::LockAccepted { .. })),
        "dora accepted her own restore"
    );
}

/// Item 2: an imported seat's lock state is unknown. While its chain runs
/// no Strict Order Mode nothing changes; the moment the chain turns it on
/// the seat is amnesiac, and once answered and past the floor the unknown
/// is cleared.
#[test]
fn an_import_turns_amnesiac_when_the_mode_comes_on() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ROSTER, 2);
    let (mut petra, _tmp, _dir) = crate::tests::support::stored_chain_signer(&b, "petra", &ROSTER);
    petra.lock_force(true);
    petra.active.as_mut().expect("active").prefs.lock_unknown = true;
    petra.chain.lock.enabled_override = Some(false);
    petra.lock_on_head_moved();
    assert_eq!(petra.chain.lock.amnesia, None, "no mode, nothing to forget");
    petra.chain.lock.enabled_override = Some(true);
    petra.lock_on_head_moved();
    assert_eq!(petra.chain.lock.amnesia, Some(None), "the mode is on: amnesiac");
    petra.chain.lock.amnesia = Some(Some(0));
    petra.lock_on_head_moved();
    assert_eq!(petra.chain.lock.amnesia, None);
    assert!(!petra.active.as_ref().expect("active").prefs.lock_unknown, "known from here on");
}

/// A Nostr coordinator holding dora's pending restore; the card anchors
/// her new device at `anchor`.
fn nostr_coordinator_with_dora_pending(anchor: &str) -> (Builder, crate::State, ChainChange) {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    coord.transport_kind = Some(molt_core::TransportKind::Nostr);
    let card = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(anchor.to_string()),
        relays: Vec::new(),
        consent: None,
    };
    coord.recovery.pending.insert(
        "dora".to_string(),
        super::membership::PendingRecovery {
            key_package: kp_hex_for(&b, "dora"),
            reply: String::new(),
            card: card.clone(),
            ticket: "t".to_string(),
            sealed: None,
            held_since: None,
            started: 0,
        },
    );
    (b, coord, card)
}

fn unfinished(st: &crate::State, member: &str) -> bool {
    st.seat_syncs(&std::collections::HashSet::new())
        .into_iter()
        .any(|s| s.member == member && s.restore_unfinished)
}

/// A `Restored` block whose re-key cannot run here (no live group: the
/// non-onion switch went off before the seal) tells the operator
/// (`recover-interrupted:`), flags the seat in status, and answers the
/// waiting device `link outdated` on its next frame; the seat's next
/// re-key clears all of it.
#[test]
fn a_restore_without_its_rekey_is_reported_and_answered() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let anchor = Builder::seat_keys(7).1;
    let (mut b, mut coord, card) = nostr_coordinator_with_dora_pending(&anchor);
    let block = b.commit(card, &["petra", "walter"]);
    assert!(coord.append_committed_block(block.clone()));
    coord.after_block_applied(&block);
    assert_eq!(coord.session.notice, "recover-interrupted:dora");
    assert!(unfinished(&coord, "dora"), "status flags the seat");
    assert!(!unfinished(&coord, "walter"));

    let outdated = |st: &crate::State, from: &str| {
        st.recovery.unsolicited_cooldown.contains_key(&("outdated:dora:run".to_string(), from.to_string()))
    };
    let stranger = Builder::seat_keys(8).1;
    coord.cmd_net_recover_ready("dora", "t", "run", &stranger, None).expect("ack");
    assert!(!outdated(&coord, &stranger), "only the waiting device is answered");
    coord.cmd_net_recover_ready("dora", "t", "run", &anchor, None).expect("ack");
    assert!(outdated(&coord, &anchor), "the waiting device hears link outdated");

    coord.rekey_reset("dora");
    assert!(!unfinished(&coord, "dora"), "a re-key clears the flag");
    assert_eq!(coord.session.notice, "", "and the notice");
    assert!(coord.recovery.interrupted.is_empty());
}

/// A seat that coordinates nothing flags the restore until the re-key
/// merges - in either order - and never raises the notice.
#[test]
fn a_bystander_flags_a_restore_until_its_rekey_merges() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let card = |b: &Builder, anchor: &str| ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(anchor.to_string()),
        relays: Vec::new(),
        consent: None,
    };
    let first = b.commit(card(&b, &"aa".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(first.clone()));
    walter.after_block_applied(&first);
    assert!(unfinished(&walter, "dora"));
    assert_eq!(walter.session.notice, "", "no notice off the coordinator");
    walter.rekey_reset("dora");
    assert!(!unfinished(&walter, "dora"));

    // the restored device spoke; a later re-key merged before its block
    // arrived (one of a device that never spoke is a take-over, C.7)
    walter.note_relinkable_spoke("dora");
    walter.rekey_reset("dora");
    let second = b.commit(card(&b, &"bb".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(second.clone()));
    walter.after_block_applied(&second);
    assert!(!unfinished(&walter, "dora"), "a re-key ahead of its block counts");
}

fn dora_restore(b: &Builder, anchor: &str) -> ChainChange {
    ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(anchor.to_string()),
        relays: Vec::new(),
        consent: None,
    }
}

/// Dora's restore card `id` reaches walter as an open vote.
fn open_restore_vote(walter: &mut crate::State, b: &Builder, id: u64, anchor: &str) {
    wire(
        walter,
        "petra",
        id,
        molt_core::WorkspaceEvent::MembershipProposed {
            id: molt_core::ProposalId(id),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: Some(anchor.to_string()),
            relays: Vec::new(),
            consent: None,
        },
    );
    assert!(walter.chain.proposal_changes.contains_key(&id), "the vote is open on walter");
}

/// Gap 23: the first restore never re-keyed (its flag stays on walter, a
/// third seat); the second's re-key merges ahead of its block. Once both
/// are here the flag is gone.
#[test]
fn a_later_restore_clears_a_flag_an_unfinished_one_left() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let first = b.commit(dora_restore(&b, &"aa".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(first.clone()));
    walter.after_block_applied(&first);
    assert!(unfinished(&walter, "dora"), "the first restore never re-keyed");

    open_restore_vote(&mut walter, &b, 40, &"bb".repeat(32));
    walter.rekey_reset("dora");
    let second = b.commit(dora_restore(&b, &"bb".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(second.clone()));
    walter.after_block_applied(&second);
    assert!(!unfinished(&walter, "dora"), "the second restore is sealed and merged");
}

/// A restore that finished, then one that genuinely never re-keyed: the
/// flag shows for the second.
#[test]
fn a_restore_after_a_finished_one_still_shows_unfinished() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let first = b.commit(dora_restore(&b, &"aa".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(first.clone()));
    walter.after_block_applied(&first);
    walter.rekey_reset("dora");
    assert!(!unfinished(&walter, "dora"));

    open_restore_vote(&mut walter, &b, 41, &"bb".repeat(32));
    let second = b.commit(dora_restore(&b, &"bb".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(second.clone()));
    walter.after_block_applied(&second);
    assert!(unfinished(&walter, "dora"), "no re-key merged for the second");
}

/// G23-1: a late re-key of restore #1 counted for open card #2 must not
/// leave a token behind once #2's own re-key lands, or restore #3 that
/// never re-keys would hide.
#[test]
fn a_late_rekey_does_not_hide_a_third_unfinished_restore() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let first = b.commit(dora_restore(&b, &"aa".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(first.clone()));
    walter.after_block_applied(&first);
    open_restore_vote(&mut walter, &b, 40, &"bb".repeat(32));
    walter.rekey_reset("dora"); // #1's, late
    let second = b.commit(dora_restore(&b, &"bb".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(second.clone()));
    walter.after_block_applied(&second);
    walter.rekey_reset("dora"); // #2's, after its block
    assert!(!unfinished(&walter, "dora"));
    let third = b.commit(dora_restore(&b, &"cc".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(third.clone()));
    walter.after_block_applied(&third);
    assert!(unfinished(&walter, "dora"), "restore #3 never re-keyed");
}

/// The cleared flag survives a reopen from the snapshot written while it
/// stood (the writer queue drained: a crash after the clear's own write).
#[test]
fn a_cleared_restore_flag_survives_a_reopen_from_an_older_snapshot() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let first = b.commit(dora_restore(&b, &"aa".repeat(32)), &["petra", "walter"]);
    assert!(walter.append_committed_block(first.clone()));
    walter.after_block_applied(&first);
    walter.snapshot_to_disk();
    walter.rekey_reset("dora");
    walter.ratchet_queued();
    assert!(!unfinished(&walter, "dora"));
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    assert!(!unfinished(&back, "dora"), "the clear was persisted");
}

/// Walter holds dora's restore sealed at height 1 (petra + walter).
fn sealed_restore() -> (Builder, crate::State, u64) {
    use molt_core::{ProposalId, ProposalState, WorkspaceEvent};
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut coord = chain_signer("petra", &b, b.blocks.clone());
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let ticket = "recovery-ticket-xyz";
    let kp_hex = &kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), ticket, kp_hex, &b.republic_id, "", &[]);
    let id = coord
        .verify_and_propose_restore("dora", &b.pk("dora"), kp_hex, ticket, &proof, "", &[], "", "")
        .expect("proposes");
    let env = walter.make_env(
        "petra".to_string(),
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(id),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: None,
            relays: Vec::new(),
            consent: None,
        },
    );
    walter.apply(&env);
    walter.receive_membership_proposal(id, MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), None);
    let petra_sig = coord.chain.pending_sigs[&id].sigs.iter().find(|a| a.member == "petra").expect("petra").sig.clone();
    walter.receive_approval(id, "petra", 1, &petra_sig);
    walter.cmd_approve(ProposalId(id), None).expect("approves");
    assert_eq!(walter.proposals[&id].state, ProposalState::Applied, "the restore sealed at 1");
    (b, walter, id)
}

/// A decision at height 1 sealed by petra and dora with a lower hash than
/// `than`.
fn lower_contender(b: &Builder, than: &ChainBlock) -> ChainBlock {
    (0..20u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 900 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            b.seal(1, change, &["petra", "dora"])
        })
        .find(|c| block_hash(&b.republic_id, c) < block_hash(&b.republic_id, than))
        .expect("a lower contender")
}

/// A restore whose block loses its height to another decision returns to
/// the vote on the seat that had applied it, with its change registered
/// again, and seals at the next height (lock off).
#[test]
fn a_restore_displaced_by_a_tip_swap_returns_to_the_vote() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let (b, mut walter, id) = sealed_restore();
    let restored = walter.chain.blocks[1].clone();
    // another decision at 1 with a lower hash takes the tip
    let other = lower_contender(&b, &restored);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(other));
    assert_ne!(walter.chain.blocks[1].change, restored.change, "the restore lost its height");
    assert_eq!(walter.proposals[&id].state, ProposalState::Proposed, "back to the vote");
    assert!(walter.chain.proposal_changes.contains_key(&id), "its change is registered again");
    assert!(walter.chain.own_approvals.contains_key(&id), "walter's stance stands");
    // petra's signature at the new height seals it again
    let change = walter.proposal_change(id).expect("change");
    let bytes = walter.signing_bytes_at(2, &change);
    let sig2 = molt_storage::identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(id, "petra", 2, &sig2);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2, "re-sealed at 2");
    assert_eq!(walter.proposals[&id].state, ProposalState::Applied);
    verify_chain(&walter.chain.blocks).expect("verifies");
}


/// The same below the tip: a re-base onto another branch drops the
/// restore and a later block; the restore returns to the vote.
#[test]
fn a_restore_dropped_by_a_rebase_returns_to_the_vote() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let (b, mut walter, id) = sealed_restore();
    let restored = walter.chain.blocks[1].clone();
    let mut ours = b.clone();
    ours.push(restored.clone());
    let later = ours.commit(
        ChainChange::Applied { proposal_id: 800, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": 800 }) },
        &["petra", "dora"],
    );
    wire(&mut walter, "petra", 40, WorkspaceEvent::Committed(later));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2);
    let other = lower_contender(&b, &restored);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(other));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "re-based onto the other branch");
    assert_eq!(walter.proposals[&id].state, ProposalState::Proposed, "back to the vote");
    assert!(walter.chain.proposal_changes.contains_key(&id), "its change is registered again");
}

/// A Nostr coordinator `petra` with a live group of petra, walter and
/// dora, dora's restore proposed; returns walter's MLS member at the same
/// epoch, the coordinator's group and its workspace dir (with its guard).
#[allow(clippy::type_complexity)] // one fixture's parts
fn rekeying_coordinator(
    b: &Builder,
) -> (
    crate::State,
    molt_net::MlsMember,
    std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
    tempfile::TempDir,
    std::path::PathBuf,
) {
    rekeying_coordinator_in(b, &["petra", "walter", "dora"])
}

/// [`rekeying_coordinator`] on a chain roster of `roster` (the MLS group
/// stays petra, walter and dora).
#[allow(clippy::type_complexity)] // one fixture's parts
fn rekeying_coordinator_in(
    b: &Builder,
    roster: &[&str],
) -> (
    crate::State,
    molt_net::MlsMember,
    std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
    tempfile::TempDir,
    std::path::PathBuf,
) {
    let mut coord = genesis_seat("petra", b, b.blocks.clone());
    let (mut stored, tmp, dir) = crate::tests::support::stored_chain_signer(b, "petra", roster);
    coord.active = stored.active.take();
    coord.next_seq = stored.next_seq;
    on_nostr(&mut coord, 10_000);
    coord.transport_kind = Some(molt_core::TransportKind::Nostr);
    coord.session.settings.relays =
        vec![molt_core::relay::RelayEntry { url: "ws://relay.example".to_string(), confirmed: true }];
    coord.clearnet_session = true;
    let mut petra = molt_net::MlsMember::new(b.key("petra"), "petra").expect("petra");
    petra.create_group().expect("group");
    let mut walter = molt_net::MlsMember::new(b.key("walter"), "walter").expect("walter");
    let dora = molt_net::MlsMember::new(b.key("dora"), "dora").expect("dora");
    let welcome = petra
        .add_members(&[walter.key_package().expect("kp"), dora.key_package().expect("kp")])
        .expect("add")
        .expect("welcome");
    walter.join_from_welcome(&welcome).expect("walter joins");
    let mls = std::sync::Arc::new(std::sync::Mutex::new(petra));
    coord.group_mls_parked = Some(mls.clone());
    coord.rebuild_group_net_for_test();
    assert!(coord.group_net.is_some(), "a running group");
    let (_, _, npk, _) = propose_dora(&mut coord, b);
    // what sealing the card folds in before the re-key runs
    coord.chain.anchors.insert("dora".to_string(), npk);
    (coord, walter, mls, tmp, dir)
}

fn owed_on_disk(dir: &std::path::Path) -> Vec<molt_core::PendingRekeyWelcome> {
    molt_storage::peek_transport_state(dir).unwrap_or_default().rekey_welcomes
}

/// **Gap 1:** the coordinator's re-key writes the owed Welcome with the
/// commit and its ratchet. An unanswering relay, a delivery report for
/// another commit and the seat still on the same device end nothing; the
/// chain naming another device ends it, and so does a relay taking it, on
/// disk too. No MLS state moves back.
#[test]
fn an_owed_welcome_ends_only_on_positive_evidence() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    for ends_by_restore in [false, true] {
        let (mut coord, _walter, mls, _tmp, dir) = rekeying_coordinator(&b);
        let before = mls.lock().expect("mls").epoch();
        coord.coordinator_rekey("dora", 1);
        assert_eq!(mls.lock().expect("mls").epoch(), before + 1, "re-keyed");
        let owed = owed_on_disk(&dir);
        assert_eq!(owed.len(), 1, "written with the commit");
        assert_eq!((owed[0].member.as_str(), owed[0].height), ("dora", 1));
        assert_eq!(coord.recovery.rekey_welcomes, owed);
        let digest = molt_net::commit_digest(&owed[0].commit);
        // the relay never answers: nothing is concluded from that
        std::thread::sleep(std::time::Duration::from_millis(300));
        coord.cmd_net_welcome_delivered("dora", &[9u8; 32]).expect("ack");
        coord.drop_superseded_welcomes();
        coord.recovery.rekey_deliveries.clear();
        coord.respawn_owed_welcomes();
        assert_eq!(owed_on_disk(&dir), owed, "still owed");
        assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "re-sent");
        if ends_by_restore {
            coord.chain.anchors.insert("dora".to_string(), "ee".repeat(32));
            coord.drop_superseded_welcomes();
        } else {
            coord.cmd_net_welcome_delivered("dora", &digest).expect("ack");
        }
        assert!(coord.recovery.rekey_welcomes.is_empty() && coord.recovery.rekey_deliveries.is_empty());
        assert!(owed_on_disk(&dir).is_empty(), "ended on disk");
        // a reopen loads what is on disk: nothing goes out again
        reopen(&mut coord, &dir);
        walter_reports(&mut coord, 0);
        assert!(coord.recovery.rekey_deliveries.is_empty(), "nothing goes out after the restart");
        assert_eq!(mls.lock().expect("mls").epoch(), before + 1, "no MLS state moved back");
    }
}

/// A re-key the disk did not take leaves this seat only once it did, and it
/// is the same commit.
#[test]
fn a_rekey_waits_for_the_disk() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, dir) = rekeying_coordinator(&b);
    let handle = coord.active.as_ref().expect("stored").handle.clone();
    let commits = || {
        let log = rt.block_on(handle.read_log_from(1)).expect("read");
        log.iter().filter(|e| matches!(e.body, WorkspaceEvent::MlsCommit { .. })).count()
    };
    assert!(handle.flush_blocking());
    handle.__seam().disk_full.store(true, SeqCst);
    coord.coordinator_rekey("dora", 1);
    let epoch = mls.lock().expect("mls").epoch();
    for _ in 0..2 {
        assert!(coord.recovery.rekey_deliveries.is_empty(), "nothing goes out");
        assert_eq!((commits(), owed_on_disk(&dir).len()), (0, 0), "nor from the log");
        coord.respawn_owed_welcomes();
    }
    handle.__seam().disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    assert_eq!((commits(), owed_on_disk(&dir).len()), (1, 1));
    coord.respawn_owed_welcomes();
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "sent now");
    assert_eq!(coord.recovery.rekey_deliveries[0].rekey.commit, owed_on_disk(&dir)[0].commit);
    assert_eq!(mls.lock().expect("mls").epoch(), epoch, "no second commit");
}

/// The reopen as `session.rs` does it: the owed list from disk.
fn reopen(coord: &mut crate::State, dir: &std::path::Path) {
    coord.recovery.rekey_deliveries.clear();
    coord.load_owed_welcomes(owed_on_disk(dir));
}

/// Walter reports its head `ahead` blocks above the coordinator's, then a beat.
fn walter_reports(coord: &mut crate::State, ahead: u64) {
    let head = coord.chain.head.as_ref().map_or(0, |h| h.height);
    let seq = coord.chain.peer_claim_seq.get("walter").map_or(1, |s| s + 1);
    coord.note_peer_claim("walter", head + ahead, Some(seq), crate::chain::PeerClaim::Head);
    on_branch_at_head(coord, "walter", seq);
    coord.chain_heal_tick();
}

/// `who`'s frame `seq` showed it holding this seat's head block.
fn on_branch_at_head(coord: &mut crate::State, who: &str, seq: u64) {
    let head = coord.chain.head.as_ref().map_or(0, |h| h.height);
    let id = coord.chain.blocks.iter().find(|b| b.height == head).map(|b| coord.block_id_of(b)).expect("the head");
    coord.chain.peer_on_branch.insert(who.to_string(), (seq, head, id, coord.presence_now()));
}

/// **Review 1 (Q5):** a reopened coordinator publishes nothing it owes
/// before the catch-up says it is level: a peer ahead holds it back, and the
/// later restore of the seat for another device that arrives by catch-up
/// ends the record. Nothing ever left.
#[test]
fn a_reopened_coordinator_owes_nothing_out_before_the_catch_up() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    reopen(&mut coord, &dir);
    coord.chain_heal_tick();
    assert!(coord.recovery.rekey_deliveries.is_empty(), "nothing before a peer reported its head");
    walter_reports(&mut coord, 1);
    assert!(coord.recovery.rekey_deliveries.is_empty(), "nothing while a peer is ahead");
    let block = {
        b.commit_restored("dora", &"ee".repeat(32), &["petra", "walter"]);
        b.blocks.last().cloned().expect("the block")
    };
    coord.receive_block_from("walter", block);
    walter_reports(&mut coord, 0);
    assert!(owed_on_disk(&dir).is_empty(), "the chain names another device");
    assert!(coord.recovery.rekey_deliveries.is_empty(), "nothing left");
}

/// **Review 1:** level after the reopen, the seat still on the record's
/// device: the Welcome goes out, with the card's relays.
#[test]
fn a_reopened_coordinator_resends_once_level() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    let mut owed = owed_on_disk(&dir);
    owed[0].link_relays = vec!["ws://card.example".to_string()];
    assert!(coord.persist_owed_for_test(owed.clone()));
    reopen(&mut coord, &dir);
    walter_reports(&mut coord, 0);
    assert_eq!(owed_on_disk(&dir), owed, "kept");
    let d = coord.recovery.rekey_deliveries.first().expect("re-sent once level");
    assert_eq!(d.link_relays, owed[0].link_relays, "with the card's relays");
}

fn tree_roster(b: &Builder) -> std::collections::BTreeMap<String, Vec<u8>> {
    ["petra", "walter", "dora"].iter().map(|m| (m.to_string(), hex::decode(b.pk(m)).expect("pk"))).collect()
}

/// The re-keying coordinator with dora's card really sealed at height 1;
/// `reachable` decides whether its group is reachable at the seal.
fn sealed_coordinator(
    b: &mut Builder,
    reachable: bool,
) -> (crate::State, molt_net::MlsMember, std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>, tempfile::TempDir, std::path::PathBuf, ChainChange) {
    let (mut coord, walter, mls, tmp, dir) = rekeying_coordinator(b);
    let card = coord.recovery.pending.get("dora").expect("the request").card.clone();
    coord.clearnet_session = reachable;
    let block = b.commit(card.clone(), &["petra", "walter"]);
    coord.receive_block(block);
    assert_eq!(coord.chain.head.as_ref().map(|h| h.height), Some(1), "the restore sealed");
    (coord, walter, mls, tmp, dir, card)
}

/// A take-over run on dora's link with a fresh KeyPackage, as its Ready
/// hands it to the coordinator.
fn take_over_run(b: &Builder, card: &ChainChange, kp: &str) -> crate::chain::AnchorFirst {
    let ChainChange::Membership { nostr_pk: Some(npk), .. } = card else { panic!("a card with an anchor") };
    let now = tokio::time::Instant::now();
    crate::chain::AnchorFirst {
        member: "dora".to_string(),
        attempt: molt_net::invite::recover_attempt_id(kp),
        started: 0,
        identity_pk: b.pk("dora"),
        key_package: kp.to_string(),
        seat_proof: String::new(),
        new_nostr_pk: npk.clone(),
        relays: Vec::new(),
        consent: String::new(),
        reply: String::new(),
        frames: Vec::new(),
        resent_at: None,
        tasks: Vec::new(),
        opened: now,
        touched: now,
        logged_at: None,
        counts: std::sync::Arc::default(),
        relink: true,
    }
}

/// **C.7 C needs no C.3:** the restore re-keyed at the seal for a run that
/// died; the same link's next run takes it over and the second re-key
/// removes that dead leaf (`restore_member` finds the seat's leaf by
/// credential). One leaf per seat, the survivor merges both and reads the
/// new device; the take-over mints no re-key-ahead token.
#[test]
fn a_second_rekey_of_one_sealed_restore_replaces_the_dead_leaf() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, mut walter, mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
    let first = coord.recovery.rekey_welcomes[0].commit.clone();
    let before = mls.lock().expect("mls").epoch();
    assert!(matches!(walter.decrypt(&first), Ok(molt_net::mls::MlsIncoming::Commit { .. })));
    assert!(coord.recovery.relinkable.contains_key("dora"), "open to a newer run");

    let mut fresh = molt_net::MlsMember::new(b.key("dora"), "dora").expect("dora");
    let kp = hex::encode(fresh.key_package().expect("kp"));
    let ticket = "11".repeat(16);
    coord.relink_ready(&ticket, take_over_run(&b, &card, &kp), "");
    assert_eq!(mls.lock().expect("mls").epoch(), before + 1, "re-keyed again");
    assert_eq!(coord.recovery.rekey_welcomes.len(), 1, "the dead run's owed Welcome is replaced");
    assert!(!coord.recovery.rekey_ahead.contains("dora"), "a take-over mints no token");
    let second = coord.recovery.rekey_welcomes[0].clone();
    assert!(matches!(walter.decrypt(&second.commit), Ok(molt_net::mls::MlsIncoming::Commit { .. })));
    fresh.join_from_welcome(&second.welcome).expect("the new device joins");
    let roster = tree_roster(&b);
    mls.lock().expect("mls").check_tree(&roster).expect("one leaf per seat at the coordinator");
    walter.check_tree(&roster).expect("one leaf per seat at the survivor");
    let wire = fresh.encrypt(b"back").expect("encrypt");
    match walter.decrypt(&wire).expect("the survivor reads the new device") {
        molt_net::mls::MlsIncoming::Application { from, plaintext } => {
            assert_eq!((from.as_str(), plaintext.as_slice()), ("dora", b"back".as_slice()));
        }
        other => panic!("expected the message: {other:?}"),
    }
}

/// The hold of dora's re-key is over and her Welcome left; its commit.
fn welcome_left(coord: &mut crate::State) -> Vec<u8> {
    let commit = coord.recovery.rekey_welcomes[0].commit.clone();
    coord.cmd_net_welcome_release("dora", &molt_net::commit_digest(&commit)).expect("the commit stands");
    commit
}

/// **Gap 17, a lost re-key:** the re-key lost the digest race after its
/// Welcome went out. The coordinator says so, never owes that Welcome
/// again, and the same link still takes the restore over.
#[test]
fn a_lost_rekey_is_reported_and_its_welcome_is_never_owed_again() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
    let ChainChange::Membership { nostr_pk: Some(anchor), .. } = &card else { panic!("a card with an anchor") };
    let commit = welcome_left(&mut coord);
    let attempt = coord.recovery.relinkable.get("dora").expect("the take-over marker").attempt.clone();
    // delivered, then the commit lost
    coord.recovery.rekey_welcomes.clear();
    coord.drop_lost_welcomes(&[molt_net::commit_digest(&commit)], |_| true);
    assert_eq!(coord.session.notice, "restore-rekey-lost:dora");
    assert!(coord.answer_sealed_run("dora", &attempt, anchor), "the dead run is still answered");
    assert!(coord.recovery.rekey_welcomes.is_empty(), "the lost Welcome is not owed again");
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_some(), "the same link takes over");
    let runs = coord.dump().sealed_runs;
    assert!(runs.len() == 1 && runs[0].welcome.is_none(), "nor after a restart: {runs:?}");
}

/// The same after its device spoke at the losing re-key's epoch, which
/// spent the link: the loss reopens it.
#[test]
fn a_lost_rekey_reopens_a_link_its_device_spent() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
    let ChainChange::Membership { nostr_pk: Some(anchor), .. } = &card else { panic!("a card with an anchor") };
    let commit = welcome_left(&mut coord);
    coord.note_relinkable_spoke("dora");
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_none(), "spent");
    coord.drop_lost_welcomes(&[molt_net::commit_digest(&commit)], |_| true);
    assert_eq!(coord.session.notice, "restore-rekey-lost:dora");
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_some(), "the same link takes over");
    assert!(coord.recovery.rekey_welcomes.is_empty(), "the lost Welcome is not owed");
}

/// After the loss the seat's old leaf is a member again: its frames at
/// the winner's epoch spend nothing, live or after a restart.
#[test]
fn a_lost_rekeys_marker_is_not_spent_by_the_old_leaf() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
    let ChainChange::Membership { nostr_pk: Some(anchor), .. } = &card else { panic!("a card with an anchor") };
    let commit = welcome_left(&mut coord);
    coord.drop_lost_welcomes(&[molt_net::commit_digest(&commit)], |_| true);
    coord.note_relinkable_spoke("dora");
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_some(), "the old leaf spent it");
    let runs = coord.dump().sealed_runs;
    assert!(runs.len() == 1 && runs[0].epoch.is_none(), "persisted without the lost epoch: {runs:?}");
    coord.recovery.relinkable.clear();
    coord.load_sealed_runs(&runs, &coord.roster());
    coord.note_relinkable_spoke("dora");
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_some(), "spent after a restart");
}

/// A contest the re-key WON reopens nothing: the device spoke, the link
/// stays spent and no notice is raised; a lost commit revives only the
/// marker whose Welcome it carried.
#[test]
fn a_won_rekey_or_another_seats_loss_reopens_no_link() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, card) = sealed_coordinator(&mut b, true);
    let ChainChange::Membership { nostr_pk: Some(anchor), .. } = &card else { panic!("a card with an anchor") };
    let commit = welcome_left(&mut coord);
    coord.note_relinkable_spoke("dora");
    let notice = coord.session.notice.clone();
    coord.drop_lost_welcomes(&[[7u8; 32]], |_| true);
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_none(), "the won re-key's link stays spent");
    assert_eq!(coord.session.notice, notice, "no notice for a won re-key");
    // another seat's spent marker, its re-key not the one that lost
    let mut other = coord.recovery.relink_spent.get("dora").cloned().expect("spent");
    if let Some(w) = other.welcome.as_mut() {
        w.commit = b"another commit".to_vec();
    }
    coord.recovery.relink_spent.insert("walter".to_string(), other);
    coord.drop_lost_welcomes(&[molt_net::commit_digest(&commit)], |_| true);
    assert!(coord.relink_target("dora", &"11".repeat(16), anchor).is_some(), "the lost one reopens");
    assert!(!coord.recovery.relinkable.contains_key("walter"), "an unrelated seat stays spent");
}

/// The notice ends with the seat's take-over or a new restore of it.
#[test]
fn a_lost_rekeys_notice_ends_with_a_new_restore_of_the_seat() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, _) = sealed_coordinator(&mut b, true);
    let commit = welcome_left(&mut coord);
    coord.drop_lost_welcomes(&[molt_net::commit_digest(&commit)], |_| true);
    assert_eq!(coord.session.notice, "restore-rekey-lost:dora");
    coord.note_restored_block("walter", Some("ee".repeat(32)));
    assert_eq!(coord.session.notice, "restore-rekey-lost:dora", "another seat's restore keeps it");
    coord.note_restored_block("dora", Some("ee".repeat(32)));
    assert_eq!(coord.session.notice, "", "a new link's restore ends it");
}

/// **C.2:** a restore sealed while the group is unreachable keeps its
/// request and KeyPackage, re-keys nothing, and re-keys by itself once the
/// group is reachable again, with a notice.
#[test]
fn a_restore_sealed_while_unreachable_rekeys_once_reachable() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let before = 1;
    let (mut coord, _walter, mls, _tmp, _dir, _) = sealed_coordinator(&mut b, false);
    assert_eq!(mls.lock().expect("mls").epoch(), before, "nothing re-keyed");
    let p = coord.recovery.pending.get("dora").expect("the request is kept");
    assert_eq!(p.sealed, Some(1));
    assert_eq!(coord.session.notice, "recover-interrupted:dora");
    coord.resume_sealed_restores();
    coord.chain_heal_tick();
    assert!(coord.recovery.pending.contains_key("dora"), "still kept");
    coord.clearnet_session = true;
    walter_reports(&mut coord, 0);
    coord.resume_sealed_restores();
    assert_eq!(mls.lock().expect("mls").epoch(), before + 1, "re-keyed by itself");
    assert!(!coord.recovery.pending.contains_key("dora"));
    assert_eq!(coord.session.notice, "recover-resumed:dora");
    assert!(coord.recovery.interrupted.is_empty());
}

/// **C.2 across a restart:** the kept request rides the engine snapshot
/// (the ticket as its fingerprint only) and, reopened, re-keys once the
/// chain is level with a peer heard since the reopen.
#[test]
fn a_kept_request_survives_a_restart_and_resumes_once_level() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, _dir, card) = sealed_coordinator(&mut b, false);
    let runs = coord.dump().sealed_runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].card, card);
    assert_ne!(runs[0].ticket_print, "11".repeat(16), "never the ticket");
    assert!(!runs[0].key_package.is_empty());
    coord.recovery.pending.clear();
    coord.recovery.held_rekeys.clear();
    coord.session.notice.clear();
    coord.load_sealed_runs(&runs, &coord.roster());
    assert_eq!(coord.session.notice, "recover-interrupted:dora", "the reloaded wait shows");
    coord.clearnet_session = true;
    // 2-of-3, the other survivor offline: it waits, visibly
    coord.chain.peer_on_branch.clear();
    for _ in 0..3 {
        coord.resume_sealed_restores();
    }
    assert_eq!(mls.lock().expect("mls").epoch(), 1, "not before a peer reported since the reopen");
    assert_eq!(coord.recovery.rekey_waits.get("dora"), Some(&"not_level"));
    walter_reports(&mut coord, 0);
    coord.resume_sealed_restores();
    assert_eq!(mls.lock().expect("mls").epoch(), 2, "resumed");
    welcome_left(&mut coord);
    let runs = coord.dump().sealed_runs;
    assert!(runs.len() == 1 && runs[0].key_package.is_empty() && runs[0].epoch == Some(1), "now open to a newer run: {runs:?}");
    // the same link's newer run still matches after the restart
    assert!(coord.relink_target("dora", &"11".repeat(16), &coord.working_nostr_pk("dora")).is_some());
}

/// **Review 2:** killed between the re-key's own write (the owed Welcome
/// on disk) and the snapshot that drops the kept request: the reopen does
/// not re-key the same KeyPackage again (that would remove the leaf its
/// device joins with the re-sent Welcome); the kept request becomes the
/// take-over marker.
#[test]
fn a_kept_request_whose_rekey_already_ran_is_not_rekeyed_again() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, _dir, _) = sealed_coordinator(&mut b, false);
    let kept = coord.dump().sealed_runs;
    coord.clearnet_session = true;
    walter_reports(&mut coord, 0);
    coord.resume_sealed_restores();
    assert_eq!(mls.lock().expect("mls").epoch(), 2, "re-keyed");
    let owed = coord.recovery.rekey_welcomes.clone();
    assert_eq!(owed.len(), 1);
    // the two stores as the kill left them: the old snapshot, the new owed list
    coord.recovery.pending.clear();
    coord.recovery.relinkable.clear();
    coord.recovery.rekey_welcomes.clear();
    coord.load_sealed_runs(&kept, &coord.roster());
    coord.load_owed_welcomes(owed);
    walter_reports(&mut coord, 0);
    coord.resume_sealed_restores();
    assert_eq!(mls.lock().expect("mls").epoch(), 2, "no second re-key");
    assert!(!coord.recovery.pending.contains_key("dora"));
    assert!(coord.recovery.relinkable.get("dora").is_some_and(|r| r.epoch == Some(1)), "the take-over marker");
}

/// **C.2:** the kept request ends only when its run withdraws (the
/// restore stays open to a newer run on the link) or a new link's restore
/// of the seat replaces it.
#[test]
fn a_kept_request_ends_only_on_withdraw_or_a_superseding_link() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, _dir, card) = sealed_coordinator(&mut b, false);
    let ChainChange::Membership { nostr_pk: Some(anchor), .. } = &card else { panic!("a card with an anchor") };
    let attempt = molt_net::invite::recover_attempt_id(&coord.recovery.pending.get("dora").expect("kept").key_package);
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.1.6", "other-run", anchor).expect("ack");
    assert!(coord.recovery.pending.contains_key("dora"), "another run's withdrawal ends nothing");
    coord.cmd_net_recover_peer_failed("dora", "cancelled", "0.1.6", &attempt, anchor).expect("ack");
    assert!(!coord.recovery.pending.contains_key("dora"), "withdrawn");
    assert!(coord.recovery.relinkable.get("dora").is_some_and(|r| r.epoch.is_none()), "open to a newer run");
    coord.clearnet_session = true;
    walter_reports(&mut coord, 0);
    coord.resume_sealed_restores();
    assert_eq!(mls.lock().expect("mls").epoch(), 1, "no re-key for a withdrawn run");

    // a superseding link: a new run's card for the seat on another anchor
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir, _) = sealed_coordinator(&mut b, false);
    assert!(!coord.readmission_in_flight("dora"), "a kept request yields to a new link");
    let ticket = "22".repeat(16);
    mint_link_for_dora(&mut coord, &b, &ticket);
    let npk = "de".repeat(32);
    let kp_hex = kp_hex_for(&b, "dora");
    let proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp_hex, &b.republic_id, &npk, &[]);
    let consent = consent_v2_for(&b, "dora", &npk, &[], 1, &coord.working_nostr_pk("dora"));
    coord
        .verify_and_propose_restore("dora", &b.pk("dora"), &kp_hex, &ticket, &proof, &npk, &[], &consent, "")
        .expect("the new link's run is proposed");
    let p = coord.recovery.pending.get("dora").expect("the new request");
    assert_eq!(p.sealed, None, "the kept request was replaced");
    assert_eq!(p.key_package, kp_hex);
}

/// **Review 5:** a kept re-key re-checks its block. A newer restore of the
/// seat sealed elsewhere during the hold: no stale commit, nothing booked.
#[test]
fn a_held_rekey_whose_seat_was_restored_again_meanwhile_is_dropped() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, _dir, _) = sealed_coordinator(&mut b, false);
    b.commit_restored("dora", &"ee".repeat(32), &["petra", "walter"]);
    let later = b.blocks.last().cloned().expect("the newer restore");
    coord.receive_block_from("walter", later);
    coord.clearnet_session = true;
    walter_reports(&mut coord, 0);
    coord.resume_sealed_restores();
    assert_eq!(mls.lock().expect("mls").epoch(), 1, "no stale commit");
    assert!(!coord.recovery.pending.contains_key("dora") && !coord.recovery.relinkable.contains_key("dora"));
    assert!(coord.recovery.rekeyed.is_empty(), "no re-keyed run recorded");
}

/// Resume a held re-key with everything else level; `true` = it was
/// dropped without a re-key, a Welcome or a record.
fn resumed_without_a_rekey(coord: &mut crate::State, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>) -> bool {
    coord.clearnet_session = true;
    walter_reports(coord, 0);
    coord.resume_sealed_restores();
    mls.lock().expect("mls").epoch() == 1
        && coord.recovery.rekey_welcomes.is_empty()
        && !coord.recovery.pending.contains_key("dora")
        && coord.recovery.rekeyed.is_empty()
}

/// **Review 5, guard 1:** the block at the held height no longer carries
/// the card (a fork took the height): no re-key, even though the seat's
/// working anchor still reads as the card's.
#[test]
fn a_held_rekey_whose_block_was_displaced_is_dropped() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, _dir, _) = sealed_coordinator(&mut b, false);
    let other = b.seal(1, ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "walter".to_string(),
        identity_pk: b.pk("walter"),
        nostr_pk: Some("ab".repeat(32)),
        relays: Vec::new(),
        consent: None,
    }, &["petra", "walter"]);
    coord.chain.blocks.retain(|x| x.height != 1);
    coord.chain.blocks.push(other);
    assert!(resumed_without_a_rekey(&mut coord, &mls));
}

/// **Review 5, guard 2:** the seat's working anchor is no longer the
/// card's (back on its earlier one): no leaf for an unanchored key, no
/// Welcome to the reverted anchor, even though the block still stands.
#[test]
fn a_held_rekey_whose_seat_anchor_moved_is_dropped() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, mls, _tmp, _dir, _) = sealed_coordinator(&mut b, false);
    let earlier = coord.anchor_before("dora", 1);
    coord.chain.anchors.insert("dora".to_string(), earlier);
    assert!(resumed_without_a_rekey(&mut coord, &mls));
}

/// **Review 4:** a take-over re-key carries no block; survivors must not
/// count it toward the seat's next restore. Survivor view: restore A1,
/// its re-key, a take-over re-key, then a restore to A2 whose coordinator
/// never re-keys: the seat shows `restore_unfinished`; its re-key then
/// proves A2 (C.10).
#[test]
fn a_take_over_rekey_does_not_shift_the_seats_next_restore() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let (a1, a2) = ("a1".repeat(32), "a2".repeat(32));
    walter.chain.anchors.insert("dora".to_string(), a1.clone());
    walter.note_restored_block("dora", Some(a1.clone()));
    walter.note_rekey_merged("dora");
    assert!(walter.rekeyed_for("dora", &a1));
    // the take-over's re-key: nothing owed, no card open
    walter.note_rekey_merged("dora");
    assert!(!walter.recovery.rekey_ahead.contains("dora"), "no token");
    walter.chain.anchors.insert("dora".to_string(), a2.clone());
    walter.note_restored_block("dora", Some(a2.clone()));
    assert!(walter.recovery.unfinished.contains("dora"), "the new restore shows unfinished");
    walter.note_rekey_merged("dora");
    assert!(!walter.recovery.unfinished.contains("dora"));
    assert!(walter.rekeyed_for("dora", &a2), "C.10's proof for the new anchor");
}

/// **Review 1:** a later restore of the seat folded into a checkpoint is
/// in the projection, not in the blocks: the reopen ends the record.
#[test]
fn a_restore_known_only_from_a_checkpoint_ends_the_owed_welcome() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    // what a checkpoint's anchors seed (`apply_chain_to_state`)
    coord.chain.anchors.insert("dora".to_string(), "ee".repeat(32));
    reopen(&mut coord, &dir);
    walter_reports(&mut coord, 0);
    assert!(owed_on_disk(&dir).is_empty(), "the projection names another device");
    assert!(coord.recovery.rekey_deliveries.is_empty(), "nothing went out");
}

/// `who` reports its head level with the coordinator, then a beat.
fn reports_level(coord: &mut crate::State, who: &str) {
    let head = coord.chain.head.as_ref().map_or(0, |h| h.height);
    let seq = coord.chain.peer_claim_seq.get(who).map_or(1, |s| s + 1);
    coord.note_peer_claim(who, head, Some(seq), crate::chain::PeerClaim::Head);
    on_branch_at_head(coord, who, seq);
    coord.chain_heal_tick();
}

/// **Re-review 1:** a re-base that displaces the `Restored` block puts the
/// seat back on its previous anchor. That is no other device: the record
/// is held (nothing sent), and the re-seal sends it.
#[test]
fn a_displaced_restore_holds_the_owed_welcome_until_it_reseals() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    let device = coord.working_nostr_pk("dora");
    coord.coordinator_rekey("dora", 1);
    assert_eq!(owed_on_disk(&dir).first().expect("owed").to, device);
    // displaced: the anchor falls back to the founding one
    coord.chain.anchors.remove("dora");
    reports_level(&mut coord, "walter");
    assert_eq!(owed_on_disk(&dir).len(), 1, "a displaced restore is no other device");
    assert!(coord.recovery.rekey_deliveries.is_empty(), "held: nothing goes out");
    coord.chain.anchors.insert("dora".to_string(), device);
    reports_level(&mut coord, "walter");
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "re-sealed: sent again");
}

/// **Third review (a):** a held record is no Welcome on its way: the old
/// link's device is answered again, as without a record.
#[test]
fn a_held_owed_welcome_does_not_mute_the_old_links_device() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, _dir) = rekeying_coordinator(&b);
    let device = coord.working_nostr_pk("dora");
    coord.coordinator_rekey("dora", 1);
    assert!(coord.welcome_owed_to("dora", &device), "owed and sendable");
    coord.chain.anchors.remove("dora");
    reports_level(&mut coord, "walter");
    assert!(!coord.welcome_owed_to("dora", &device), "held: the device is not muted");
}

/// **Third review (b):** displaced, and its card left the vote (declined):
/// the restore died. The held record ends - but only once n-m peers
/// reported their head since the hold began, so a card a catch-up still
/// brings back is not mistaken for gone.
#[test]
fn a_held_owed_welcome_ends_once_its_card_is_gone_and_the_seat_is_level() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.presence.clock_override = Some(1_800_000_000);
    coord.coordinator_rekey("dora", 1);
    reports_level(&mut coord, "walter");
    // displaced: its card returns to the vote
    coord.presence.clock_override = Some(1_800_000_100);
    coord.chain.anchors.remove("dora");
    coord.chain_heal_tick();
    assert_eq!(owed_on_disk(&dir).len(), 1, "held while its card is open");
    // declined: the card leaves the vote; walter's head is older than the hold
    coord.chain.proposal_changes.retain(|_, c| !matches!(c, ChainChange::Membership { member, .. } if member == "dora"));
    coord.chain_heal_tick();
    assert_eq!(owed_on_disk(&dir).len(), 1, "no head report since the hold: not yet evidence");
    reports_level(&mut coord, "walter");
    assert!(owed_on_disk(&dir).is_empty(), "the restore died: the record ends");
}

/// **Re-review 2:** with n=5 and m=2 a later restore the coordinator did
/// not sign has a signer among any 3 of walter, erin and fred: the reopen
/// waits for 3 head reports, whatever `last_seen` says.
#[test]
fn a_reopen_waits_for_n_minus_m_head_reports() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let roster = ["petra", "walter", "dora", "erin", "fred"];
    let b = Builder::new(&roster, 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator_in(&b, &roster);
    coord.coordinator_rekey("dora", 1);
    reopen(&mut coord, &dir);
    for (who, sent) in [("walter", false), ("dora", false), ("erin", false), ("fred", true)] {
        reports_level(&mut coord, who);
        assert_eq!(!coord.recovery.rekey_deliveries.is_empty(), sent, "after {who}");
    }
}

/// M1: a head claim naming no block (a vote refusal, a lock nack) is no
/// fresh on-branch evidence: walter's only on-branch report predates the
/// reopen, so the Welcome stays held until a frame shows its block again.
#[test]
fn a_head_claim_naming_no_block_does_not_release_a_reopen() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    coord.presence.clock_override = Some(1_800_000_000);
    reports_level(&mut coord, "walter");
    coord.presence.clock_override = Some(1_800_000_100);
    reopen(&mut coord, &dir);
    let head = coord.chain.head.as_ref().map_or(0, |h| h.height);
    let seq = coord.chain.peer_claim_seq.get("walter").map_or(1, |s| s + 1);
    // what `VoteRefused` does: a head, no block
    coord.note_peer_claim("walter", head, Some(seq), crate::chain::PeerClaim::Head);
    coord.chain_heal_tick();
    assert!(coord.recovery.rekey_deliveries.is_empty(), "an on-branch report older than the reopen releases nothing");
    reports_level(&mut coord, "walter");
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "a fresh on-branch report releases it");
}

/// The reopen's catch-up request is answered by a level peer with its head
/// report: that answer releases the owed Welcome, no beacon needed.
#[test]
fn a_reopen_is_released_by_a_level_peers_answer_to_its_open_request() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    let t = 1_800_000_000;
    coord.presence.clock_override = Some(t);
    reopen(&mut coord, &dir);
    coord.chain.lock.outbox.clear();
    coord.request_catchup_on_open();
    let ask = coord
        .chain
        .lock
        .outbox
        .iter()
        .find(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. }))
        .expect("the open's request")
        .body
        .clone();
    coord.chain_heal_tick();
    assert!(coord.recovery.rekey_deliveries.is_empty(), "held before any head report");
    let mut walter = chain_peer_3("walter", &b);
    walter.presence.clock_override = Some(t);
    walter.chain_heal_tick();
    walter.chain.lock.outbox.clear();
    wire(&mut walter, "petra", 1_000, ask);
    let answer = walter
        .chain
        .lock
        .outbox
        .iter()
        .find(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. }))
        .expect("walter answers the open")
        .body
        .clone();
    let seq = coord.chain.peer_claim_seq.get("walter").map_or(1, |s| s + 1);
    wire(&mut coord, "walter", seq, answer);
    assert_eq!(coord.chain.peer_head_at.get("walter"), Some(&t), "the answer stamps the head report");
    coord.chain_heal_tick();
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "released on the next beat");
}

/// A head report counts toward the release only on this seat's branch: a
/// peer at the coordinator's height on another branch holds the Welcome
/// (a later restore may be sealed there); the same peer level releases it.
#[test]
fn a_diverged_peers_report_does_not_release_a_reopen() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    reopen(&mut coord, &dir);
    let head = coord.chain.head.as_ref().map_or(0, |h| h.height);
    let held = coord.chain.blocks.iter().find(|x| x.height == head).map(|x| coord.block_id_of(x)).expect("the head");
    let at = |hash: String| WorkspaceEvent::chain_request(head + 2, vec![molt_core::HeightHash { height: head, hash }]);
    let seq = coord.chain.peer_claim_seq.get("walter").map_or(1, |s| s + 1);
    wire(&mut coord, "walter", seq, at("ab".repeat(32)));
    coord.chain_heal_tick();
    assert!(coord.recovery.rekey_deliveries.is_empty(), "a report off this branch releases nothing");
    wire(&mut coord, "walter", seq + 1, at(held));
    coord.chain_heal_tick();
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "level: released");
}

/// **Re-review 2:** an open restore card for the seat naming another device
/// holds the record; once it is gone the Welcome goes out.
#[test]
fn a_restore_card_for_another_device_holds_the_owed_welcome() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    let card = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some("ee".repeat(32)),
        relays: Vec::new(),
        consent: None,
    };
    coord.chain.proposal_changes.insert(777, card);
    reopen(&mut coord, &dir);
    reports_level(&mut coord, "walter");
    assert!(coord.recovery.rekey_deliveries.is_empty(), "held while the card is open");
    assert_eq!(owed_on_disk(&dir).len(), 1, "kept");
    coord.chain.proposal_changes.remove(&777);
    reports_level(&mut coord, "walter");
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "sent once the card is gone");
}

/// **Re-review 3:** a frame from the restored seat that opens at the re-key's
/// epoch proves its device holds the group: the record ends.
#[test]
fn a_frame_from_the_restored_seat_ends_the_owed_welcome() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    coord.coordinator_rekey("dora", 1);
    let ts = 1_751_000_000;
    let env = molt_core::EventEnvelope {
        prev_seq: 0,
        seq: 1,
        ts,
        by: "dora".to_string(),
        body: molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(molt_core::MessageId([7u8; 16]), "dora", "back", ts)),
    };
    coord.cmd_net_delivered("dora".to_string(), env, None).expect("delivered");
    assert!(owed_on_disk(&dir).is_empty(), "the device spoke at the new epoch");
    assert!(coord.recovery.rekey_deliveries.is_empty());
}

/// **Review 4:** an evicted coordinator owes nothing: the eviction ends
/// its records, and a reopen while evicted sends none.
#[test]
fn an_evicted_coordinator_ends_its_owed_welcomes() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    for at_reopen in [false, true] {
        let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
        coord.coordinator_rekey("dora", 1);
        if at_reopen {
            coord.delivery.evicted = true;
            reopen(&mut coord, &dir);
            walter_reports(&mut coord, 0);
        } else {
            coord.enter_evicted("walter");
        }
        assert!(owed_on_disk(&dir).is_empty(), "at_reopen={at_reopen}");
        assert!(coord.recovery.rekey_deliveries.is_empty(), "at_reopen={at_reopen}");
    }
}

/// **Guard at the open:** the reopen reads the projection. The same
/// device's `Restored` block keeps the owed Welcome; a later one for another
/// device ends it.
#[test]
fn an_owed_welcome_ends_at_the_open_when_the_chain_restored_the_seat_again() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir) = rekeying_coordinator(&b);
    let height = u64::try_from(b.blocks.len()).expect("small chain");
    coord.coordinator_rekey("dora", height);
    let to = owed_on_disk(&dir).first().expect("owed").to.clone();
    // its card re-based one height up
    b.commit_applied(99, &["petra", "walter"]);
    b.commit_restored("dora", &to, &["petra", "walter"]);
    coord.chain.blocks.clone_from(&b.blocks);
    coord.apply_chain_to_state();
    reopen(&mut coord, &dir);
    walter_reports(&mut coord, 0);
    assert_eq!(owed_on_disk(&dir).len(), 1, "its own device's block keeps it");
    assert_eq!(coord.recovery.rekey_deliveries.len(), 1, "re-sent");
    b.commit_restored("dora", &"ee".repeat(32), &["petra", "walter"]);
    coord.chain.blocks.clone_from(&b.blocks);
    coord.apply_chain_to_state();
    assert!(owed_on_disk(&dir).is_empty() && coord.recovery.rekey_deliveries.is_empty(), "another device's block ends it");
}

/// **Guard (ii):** the coordinator's own re-key loses a contest to a
/// lower-digest re-key of the same seat: the group rewinds onto the winner
/// (the contest rule as before) and the owed Welcome ends with it, so no
/// device is welcomed onto a branch nobody is on.
#[test]
fn an_owed_welcome_ends_when_its_own_commit_loses() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    // a fresh setup per try: one candidate is lower with 1/2, so 64 tries
    // fail with 2^-64 (a single own digest could be the lowest of any draw)
    let (mut coord, mls, _tmp, dir, lower) = (0..64)
        .find_map(|_| {
            let (mut coord, walter, mls, tmp, dir) = rekeying_coordinator(&b);
            let at = walter.snapshot().expect("walter at the epoch");
            coord.coordinator_rekey("dora", 1);
            let own = owed_on_disk(&dir).first().expect("owed").commit.clone();
            let mut w = molt_net::MlsMember::restore(&at).expect("restore");
            let kp = molt_net::MlsMember::new(b.key("dora"), "dora").expect("d").key_package().expect("kp");
            let (k, _) = w.restore_member("dora", &kp).expect("walter re-keys dora");
            (molt_net::commit_digest(&k) < molt_net::commit_digest(&own)).then_some((coord, mls, tmp, dir, k))
        })
        .expect("a lower digest within 64 tries");
    let outcome = mls.lock().expect("mls").decrypt(&lower).expect("the contest");
    assert!(matches!(outcome, molt_net::MlsIncoming::CommitRewound { .. }), "{outcome:?}");
    coord.drain_rekeys(&mls);
    assert!(coord.recovery.rekey_welcomes.is_empty(), "the lost commit's Welcome ends");
    assert!(owed_on_disk(&dir).is_empty(), "on disk too");
}

/// Dora's restore card `id` with transport anchor `npk` on `st`, as the
/// gossip lands it.
fn restore_card(st: &mut crate::State, b: &Builder, id: u64, npk: &str, consent: Option<String>) -> ChainChange {
    use molt_core::{ProposalId, WorkspaceEvent};
    let env = st.make_env(
        "petra".to_string(),
        WorkspaceEvent::MembershipProposed {
            id: ProposalId(id),
            op: MembershipOp::Restored,
            member: "dora".to_string(),
            identity_pk: b.pk("dora"),
            nostr_pk: Some(npk.to_string()),
            relays: Vec::new(),
            consent: consent.clone(),
        },
    );
    st.apply(&env);
    st.receive_membership_proposal(id, MembershipOp::Restored, "dora", &b.pk("dora"), Some(npk.to_string()), Vec::new(), consent);
    st.chain.proposal_changes[&id].clone()
}

/// Seal card `id` on walter at its head + 1: petra's signature, walter's vote.
fn seal_card(walter: &mut crate::State, b: &Builder, id: u64) {
    let height = walter.chain.head.as_ref().expect("head").height + 1;
    let change = walter.proposal_change(id).expect("change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(height, &change));
    walter.receive_approval(id, "petra", height, &sig);
    walter.cmd_approve(molt_core::ProposalId(id), None).expect("approves");
    assert_eq!(walter.chain.head.as_ref().expect("head").height, height, "sealed");
}

/// Review F1: two consented cards of one seat (3-of-4: consent and one
/// signature keep each open); the first seals and is displaced. THAT card
/// reopens with its own change; the other keeps its own.
#[test]
fn a_displaced_restore_reopens_the_card_it_sealed() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let (n1, n2) = ("d1".repeat(32), "d2".repeat(32));
    let c1 = restore_card(&mut walter, &b, 5, &n1, Some(consent_for(&b, "dora", &n1)));
    let c2 = restore_card(&mut walter, &b, 6, &n2, Some(consent_for(&b, "dora", &n2)));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 0, "both open");
    seal_card(&mut walter, &b, 5);
    let restored = walter.chain.blocks[1].clone();
    assert_eq!(restored.change, c1);
    let other = (0..20u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 900 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            b.seal(1, change, &["petra", "dora", "erika"])
        })
        .find(|c| block_hash(&b.republic_id, c) < block_hash(&b.republic_id, &restored))
        .expect("a lower contender");
    wire(&mut walter, "erika", 50, WorkspaceEvent::Committed(other));
    assert_eq!(walter.proposals[&5].state, ProposalState::Proposed, "the sealed card reopens");
    assert_eq!(walter.chain.proposal_changes[&5], c1);
    assert_eq!(walter.chain.proposal_changes[&6], c2, "the other card keeps its own change");
}

/// Two restores of one seat in one dropped suffix map to their own cards.
#[test]
fn two_dropped_restores_of_one_seat_reopen_their_own_cards() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let c1 = restore_card(&mut walter, &b, 5, &"d1".repeat(32), None);
    seal_card(&mut walter, &b, 5);
    let c2 = restore_card(&mut walter, &b, 8, &"d2".repeat(32), None);
    seal_card(&mut walter, &b, 8);
    let first = walter.chain.blocks[1].clone();
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(lower_contender(&b, &first)));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "re-based");
    for (id, change) in [(5, c1), (8, c2)] {
        assert_eq!(walter.proposals[&id].state, ProposalState::Proposed, "{id} reopens");
        assert_eq!(walter.chain.proposal_changes[&id], change, "{id} keeps its own change");
    }
}

/// The m-1 + consent path: a consented restore displaced re-seals at the
/// new height with the same consent and the proposer's re-signature.
#[test]
fn a_displaced_consented_restore_re_seals_with_its_consent() {
    use molt_core::WorkspaceEvent;
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let consent = consent_for(&b, "dora", "");
    let id = petra.propose_membership(MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), Some(consent));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "petra + consent");
    let restored = petra.chain.blocks[1].clone();
    let other = (0..20u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 900 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            b.seal(1, change, &["walter", "dora"])
        })
        .find(|c| block_hash(&b.republic_id, c) < block_hash(&b.republic_id, &restored))
        .expect("a lower contender");
    wire(&mut petra, "walter", 50, WorkspaceEvent::Committed(other));
    let head = petra.chain.head.as_ref().expect("head");
    assert_eq!(head.height, 2, "re-sealed at the new height");
    assert_eq!(petra.chain.blocks[2].change, restored.change, "with the same consent");
    assert!(petra.proposals.get(&id).is_some_and(|p| p.state == molt_core::ProposalState::Applied));
    verify_chain(&petra.chain.blocks).expect("verifies");
}


// C.10 runs on a chain without the `height-rank` key: at one height the
// lower identity wins, so a card can displace a `Restored` block.

/// A decision at height 1 sealed by `signers` with a lower identity than
/// `than` (no `height-rank` key).
fn lower_card_unranked(b: &Builder, than: &ChainBlock, signers: &[&str]) -> ChainBlock {
    (0..20u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 900 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            b.seal(1, change, signers)
        })
        .find(|c| block_hash(&b.republic_id, c) < block_hash(&b.republic_id, than))
        .expect("a lower contender")
}

/// Dora's frames reach `st` now.
fn hear_dora(st: &mut crate::State) {
    let now = st.presence_now();
    st.note_frame_heard("dora", now);
}

/// Petra seals dora's consented restore at 1; `rekeyed`: its re-key merged
/// here (else it failed or never ran).
fn coordinator_sealed(rekeyed: bool) -> (Builder, crate::State, u64, ChainBlock) {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let consent = consent_for(&b, "dora", "");
    let id = petra.propose_membership(MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), Some(consent));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "sealed at 1");
    if rekeyed {
        petra.rekey_reset("dora");
    }
    let restored = petra.chain.blocks[1].clone();
    (b, petra, id, restored)
}

/// C.10, the field shape (§A3): a card displaces the restore on the
/// coordinator while the restored device is heard. Its frames are the new
/// device's (the re-key merged here), so it seals again, and the seat is
/// not flagged unfinished after the second apply.
#[test]
fn a_displaced_restore_re_seals_while_its_device_is_heard() {
    use molt_core::WorkspaceEvent;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (b, mut petra, _, restored) = coordinator_sealed(true);
    hear_dora(&mut petra);
    wire(&mut petra, "walter", 50, WorkspaceEvent::Committed(lower_card_unranked(&b, &restored, &["walter", "dora"])));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2, "re-sealed at the new height");
    assert_eq!(petra.chain.blocks[2].change, restored.change);
    assert!(!unfinished(&petra, "dora"), "its re-key merged before the return");
}

/// The re-key failed or never merged here: the seat heard may be the old
/// device, so the returned restore stays held.
#[test]
fn a_displaced_restore_without_its_rekey_stays_held_while_the_seat_is_heard() {
    use molt_core::WorkspaceEvent;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (b, mut petra, id, restored) = coordinator_sealed(false);
    hear_dora(&mut petra);
    wire(&mut petra, "walter", 50, WorkspaceEvent::Committed(lower_card_unranked(&b, &restored, &["walter", "dora"])));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "held");
    assert_eq!(petra.proposals[&id].state, molt_core::ProposalState::Proposed, "returned, not sealed");
}

/// Walter seals dora's restore at 1 and a later block; the other branch
/// (no `height-rank` key) drops both. `rekeyed` as in [`coordinator_sealed`].
fn survivor_rebased(rekeyed: bool) -> (Builder, crate::State, u64) {
    use molt_core::{ProposalState, WorkspaceEvent};
    let (b, mut walter, id) = sealed_restore();
    if rekeyed {
        walter.rekey_reset("dora");
    }
    let restored = walter.chain.blocks[1].clone();
    let mut ours = b.clone();
    ours.push(restored.clone());
    let later = ours.commit(
        ChainChange::Applied { proposal_id: 800, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": 800 }) },
        &["petra", "dora"],
    );
    wire(&mut walter, "petra", 40, WorkspaceEvent::Committed(later));
    hear_dora(&mut walter);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(lower_card_unranked(&b, &restored, &["petra", "dora"])));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "re-based onto the other branch");
    assert_eq!(walter.proposals[&id].state, ProposalState::Proposed, "back to the vote");
    // petra re-based too and says so: its claim at 2 named the old branch
    let top = walter.chain.head.as_ref().map(|h| molt_core::HeightHash { height: h.height, hash: h.hash.clone() }).expect("head");
    wire(&mut walter, "petra", 41, WorkspaceEvent::chain_request(2, vec![top]));
    // the re-base asked above the head: behind until that ask retires
    assert_eq!(walter.chain.catchup_from, Some(2));
    walter.chain.catchup_from = None;
    let change = walter.proposal_change(id).expect("change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(2, &change));
    walter.receive_approval(id, "petra", 2, &sig);
    (b, walter, id)
}

/// C.10 on a seat that did not coordinate, through a deep re-base: petra's
/// standing re-signature seals it again although dora is heard.
#[test]
fn a_rebased_restore_re_seals_on_a_survivor_while_its_device_is_heard() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (_, walter, id) = survivor_rebased(true);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2, "re-sealed at 2");
    assert_eq!(walter.proposals[&id].state, molt_core::ProposalState::Applied);
    assert!(!unfinished(&walter, "dora"));
}

/// The same on a survivor that never merged the re-key: held.
#[test]
fn a_rebased_restore_stays_held_on_a_survivor_without_its_rekey() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (_, walter, _) = survivor_rebased(false);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "held");
}

/// `st` holds the evidence that `change`'s re-key merged.
pub(crate) fn note_rekeyed(st: &mut crate::State, change: &ChainChange) {
    let ChainChange::Membership { member, nostr_pk, .. } = change else { panic!("membership") };
    st.recovery.rekeyed_anchors.push_back((member.clone(), nostr_pk.clone().unwrap_or_default()));
}

/// Petra holds dora's open restore (never sealed here) while dora is heard;
/// its re-key's evidence is in place.
fn held_open_restore() -> (crate::State, u64, ChainChange) {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    hear_dora(&mut petra);
    let consent = consent_for(&b, "dora", "");
    let id = petra.propose_membership(MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), Some(consent));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 0, "held: the seat is live");
    let change = petra.chain.proposal_changes[&id].clone();
    note_rekeyed(&mut petra, &change);
    (petra, id, change)
}

/// A restore that never sealed here still waits for a live seat.
#[test]
fn an_open_restore_still_waits_for_a_heard_seat() {
    let (mut petra, _, _) = held_open_restore();
    petra.drain_held_seals();
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 0);
}

/// The record names the card AND its change: another change under the
/// same id lifts nothing.
#[test]
fn a_record_of_another_change_does_not_lift_the_hold() {
    let (mut petra, id, change) = held_open_restore();
    let ChainChange::Membership { op, member, identity_pk, relays, consent, .. } = change else {
        panic!("membership");
    };
    let other = ChainChange::Membership { op, member, identity_pk, nostr_pk: Some("d9".repeat(32)), relays, consent };
    petra.chain.sealed_restores.push_back((id, other));
    petra.drain_held_seals();
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 0, "still held");
}

/// A record with no flag and no evidence (a replayed `Committed` never runs
/// `note_restored_block`): the absent flag proves no re-key, so it holds.
#[test]
fn a_record_without_rekey_evidence_does_not_lift_the_hold() {
    let (mut petra, id, change) = held_open_restore();
    petra.recovery.rekeyed_anchors.clear();
    assert!(!unfinished(&petra, "dora"), "no flag either");
    petra.chain.sealed_restores.push_back((id, change));
    petra.drain_held_seals();
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 0, "still held");
}

/// A fork holds even a returned restore; once settled it seals.
#[test]
fn a_returned_restore_still_waits_for_a_fork() {
    let (mut petra, id, change) = held_open_restore();
    petra.chain.sealed_restores.push_back((id, change));
    let fork = petra.chain.blocks[0].clone();
    petra.chain.fork_candidates.insert(5, fork);
    petra.drain_held_seals();
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 0, "held on a fork");
    petra.chain.fork_candidates.clear();
    petra.drain_held_seals();
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "sealed once settled");
}

/// A cut makes the restores below it final: their records go.
#[test]
fn a_cut_prunes_the_sealed_restores() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter, _) = sealed_restore();
    assert_eq!(walter.chain.sealed_restores.len(), 1);
    let hash = checkpoint_state_hash(&checkpoint_state(&walter.chain.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint { upto: 1, state_hash: hash };
    for peer in ["petra", "dora"] {
        let sig = molt_storage::identity_sign(b.key(peer), &walter.signing_bytes_at(2, &change));
        walter.receive_approval(40, peer, 2, &sig);
    }
    assert_eq!(walter.chain.blocks.len(), 1, "the cut sealed and pruned");
    assert!(walter.chain.sealed_restores.is_empty(), "the record went with the cut");
}

/// Only `Restored` blocks are recorded.
#[test]
fn a_joined_block_is_not_recorded() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let id = petra.propose_membership(MembershipOp::Joined, "erik", &"ee".repeat(32), None, Vec::new(), None);
    let change = petra.chain.proposal_changes[&id].clone();
    petra.settle_membership_records(&change);
    assert!(petra.chain.sealed_restores.is_empty());
}

/// C.10 across a restart between the seal and the displacement: the
/// record survives, the card returns and seals again, the device heard.
#[test]
fn a_restore_displaced_after_a_restart_reopens_its_card_and_re_seals() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut petra, _tmp, dir) = crate::tests::stored_chain_signer(&b, "petra", &["petra", "walter", "dora"]);
    let consent = consent_for(&b, "dora", "");
    let id = petra.propose_membership(MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), Some(consent));
    petra.rekey_reset("dora");
    petra.ratchet_queued();
    let restored = petra.chain.blocks[1].clone();
    let card = lower_card_unranked(&b, &restored, &["walter", "dora"]);
    b.push(restored.clone());
    let mut petra = crate::tests::reopen_chain_signer(petra, &dir, &b, "petra", true);
    assert_eq!(petra.chain.sealed_restores.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![id], "the record survives");
    hear_dora(&mut petra);
    wire(&mut petra, "walter", 50, WorkspaceEvent::Committed(card));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2, "re-sealed at the new height");
    assert_eq!(petra.proposals[&id].state, ProposalState::Applied);
}

/// Hard-killed, and the record lost (a store of an older build): the
/// fallback finds the card, records it, and it seals again, the device heard.
#[test]
fn a_restore_displaced_after_a_hard_kill_returns_to_the_vote() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut petra, _tmp, dir) = crate::tests::stored_chain_signer(&b, "petra", &["petra", "walter", "dora"]);
    let consent = consent_for(&b, "dora", "");
    let id = petra.propose_membership(MembershipOp::Restored, "dora", &b.pk("dora"), None, Vec::new(), Some(consent));
    petra.rekey_reset("dora");
    petra.ratchet_queued();
    let restored = petra.chain.blocks[1].clone();
    let card = lower_card_unranked(&b, &restored, &["walter", "dora"]);
    b.push(restored.clone());
    let mut petra = crate::tests::reopen_chain_signer(petra, &dir, &b, "petra", false);
    petra.chain.sealed_restores.clear();
    hear_dora(&mut petra);
    wire(&mut petra, "walter", 50, WorkspaceEvent::Committed(card));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2, "re-sealed at the new height");
    assert_eq!(petra.proposals[&id].state, ProposalState::Applied);
}

/// A survivor that sealed a gossiped restore card, hard-killed between
/// the seal and the displacement: the card returns, not `card=unknown`.
#[test]
fn a_survivor_restarted_before_the_displacement_reopens_the_card() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    open_restore_vote(&mut walter, &b, 5, &"d1".repeat(32));
    seal_card(&mut walter, &b, 5);
    let restored = walter.chain.blocks[1].clone();
    let card = lower_card_unranked(&b, &restored, &["petra", "dora"]);
    b.push(restored.clone());
    let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(card));
    assert_eq!(walter.proposals[&5].state, ProposalState::Proposed, "the card returns");
    let change = walter.proposal_change(5).expect("its change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(2, &change));
    walter.receive_approval(5, "petra", 2, &sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2, "re-sealed at 2");
}

/// A note card at `height` on `prev_chain`'s head sealed by petra and dora,
/// with a lower identity than `than`.
fn lower_card_at(prev_chain: &Builder, height: u64, than: &ChainBlock) -> ChainBlock {
    (0..40u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 700 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            prev_chain.seal(height, change, &["petra", "dora"])
        })
        .find(|c| block_hash(&prev_chain.republic_id, c) < block_hash(&prev_chain.republic_id, than))
        .expect("a lower card")
}

/// Walter's returned card 8 (R2, anchor d2) asks to re-seal at 3, dora
/// heard; `true` = it sealed.
fn r2_returns_and_re_seals(b: &Builder, walter: &mut crate::State, r1: &ChainBlock, r2: &ChainBlock) -> bool {
    use molt_core::{ProposalState, WorkspaceEvent};
    let mut on_r1 = b.clone();
    on_r1.push(r1.clone());
    wire(walter, "dora", 60, WorkspaceEvent::Committed(lower_card_at(&on_r1, 2, r2)));
    assert_eq!(walter.proposals[&8].state, ProposalState::Proposed, "R2 returns");
    hear_dora(walter);
    let change = walter.proposal_change(8).expect("its change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(3, &change));
    walter.receive_approval(8, "petra", 3, &sig);
    walter.chain.head.as_ref().expect("head").height == 3
}

/// N1: two restores of one seat applied, then ONE re-key merges (R1's or
/// R2's - it does not say): no evidence for either, so the returned R2
/// stays held while the seat is heard.
#[test]
fn a_rekey_after_two_restores_of_one_seat_proves_neither() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    restore_card(&mut walter, &b, 5, &"d1".repeat(32), None);
    seal_card(&mut walter, &b, 5);
    restore_card(&mut walter, &b, 8, &"d2".repeat(32), None);
    seal_card(&mut walter, &b, 8);
    walter.rekey_reset("dora");
    let (r1, r2) = (walter.chain.blocks[1].clone(), walter.chain.blocks[2].clone());
    assert!(!r2_returns_and_re_seals(&b, &mut walter, &r1, &r2), "held");
}

/// N1, the one-re-base variant: R1's re-key merges while only R2's card
/// is open here, then one re-base adopts R1 and R2 together.
#[test]
fn a_rekey_before_one_rebase_of_two_restores_proves_neither() {
    use molt_core::WorkspaceEvent;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let c2 = restore_card(&mut walter, &b, 8, &"d2".repeat(32), None);
    let ChainChange::Membership { op, member, identity_pk, relays, consent, .. } = c2.clone() else {
        panic!("membership");
    };
    let c1 = ChainChange::Membership { op, member, identity_pk, nostr_pk: Some("d1".repeat(32)), relays, consent };
    walter.rekey_reset("dora");
    let mut theirs = b.clone();
    let r1 = theirs.commit(c1, &["petra", "walter"]);
    let r2 = theirs.commit(c2, &["petra", "walter"]);
    // walter's own branch: two notes, the first above R1
    let mut ours = b.clone();
    let x = (0..40u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 600 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            ours.seal(1, change, &["petra", "dora"])
        })
        .find(|c| block_hash(&b.republic_id, c) > block_hash(&b.republic_id, &r1))
        .expect("a higher note");
    ours.push(x.clone());
    let y = ours.commit(
        ChainChange::Applied { proposal_id: 690, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": 690 }) },
        &["petra", "dora"],
    );
    wire(&mut walter, "petra", 40, WorkspaceEvent::Committed(x));
    wire(&mut walter, "petra", 41, WorkspaceEvent::Committed(y));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2);
    wire(&mut walter, "petra", 42, WorkspaceEvent::Committed(r2.clone()));
    wire(&mut walter, "petra", 43, WorkspaceEvent::Committed(r1.clone()));
    assert_eq!(walter.chain.blocks[2].change, r2.change, "one re-base adopted R1 and R2");
    assert!(!r2_returns_and_re_seals(&b, &mut walter, &r1, &r2), "held");
}

/// F3 through the real drain: walter, a bystander, merges and drains the
/// re-key that then loses the contest; the drain of the rewind withdraws
/// its evidence and owes it again, the winner's stands.
#[test]
fn a_rewound_rekey_is_withdrawn_and_owed_again_on_a_bystander() {
    let key = |seed: u8| molt_storage::SigningKey::from_bytes(&[seed; 32]);
    let mut wm = molt_net::MlsMember::new(&key(1), "walter").expect("walter");
    let mut pm = molt_net::MlsMember::new(&key(2), "petra").expect("petra");
    let mut dm = molt_net::MlsMember::new(&key(3), "dora").expect("dora");
    wm.create_group().expect("group");
    let welcome = wm.add_members(&[pm.key_package().expect("kp"), dm.key_package().expect("kp")]).expect("add").expect("welcome");
    pm.join_from_welcome(&welcome).expect("petra joins");
    dm.join_from_welcome(&welcome).expect("dora joins");
    let dora2 = molt_net::MlsMember::new(&key(4), "dora").expect("dora2").key_package().expect("kp");
    let petra2 = molt_net::MlsMember::new(&key(5), "petra").expect("petra2").key_package().expect("kp");
    let (by_petra, _w) = pm.restore_member("dora", &dora2).expect("petra re-keys dora");
    let (by_dora, _w) = dm.restore_member("petra", &petra2).expect("dora re-keys petra");
    let petra_wins = molt_net::commit_digest(&by_petra) < molt_net::commit_digest(&by_dora);
    let (lost, won, lost_seat, won_seat) =
        if petra_wins { (by_dora, by_petra, "petra", "dora") } else { (by_petra, by_dora, "dora", "petra") };
    let mut walter = owed_seat();
    walter.note_restored_block("dora", Some("d1".repeat(32)));
    walter.note_restored_block("petra", Some("p1".repeat(32)));
    let anchor = |seat: &str| if seat == "dora" { "d1".repeat(32) } else { "p1".repeat(32) };
    wm.decrypt(&lost).expect("merges the loser");
    let mls = std::sync::Arc::new(std::sync::Mutex::new(wm));
    walter.drain_rekeys(&mls);
    assert!(walter.rekeyed_for(lost_seat, &anchor(lost_seat)), "proven at the merge");
    mls.lock().expect("lock").decrypt(&won).expect("the contest");
    walter.drain_rekeys(&mls);
    assert!(!walter.rekeyed_for(lost_seat, &anchor(lost_seat)), "withdrawn");
    assert!(unfinished(&walter, lost_seat), "owed again");
    assert!(walter.rekeyed_for(won_seat, &anchor(won_seat)), "the winner's stands");
    walter.note_rekey_merged(lost_seat);
    assert!(walter.rekeyed_for(lost_seat, &anchor(lost_seat)), "the re-issued re-key proves it");
}

/// Walter, petra and dora in one group; `rekeyers` (seat, re-keyed seat,
/// key seed) each build a re-key at the same epoch. Walter's group state
/// and the commits in that order.
fn rival_rekeys(rekeyers: &[(&str, &str, u8)]) -> (molt_net::MlsMember, Vec<Vec<u8>>) {
    let key = |seed: u8| molt_storage::SigningKey::from_bytes(&[seed; 32]);
    let seats = ["walter", "petra", "dora", "carol"];
    let mut members: Vec<molt_net::MlsMember> =
        seats.iter().zip(1u8..).map(|(s, i)| molt_net::MlsMember::new(&key(i), s).expect("member")).collect();
    members[0].create_group().expect("group");
    let kps: Vec<Vec<u8>> = members[1..].iter().map(|m| m.key_package().expect("kp")).collect();
    let welcome = members[0].add_members(&kps).expect("add").expect("welcome");
    for m in &mut members[1..] {
        m.join_from_welcome(&welcome).expect("joins");
    }
    let commits = rekeyers
        .iter()
        .map(|(by, seat, seed)| {
            let at = seats.iter().position(|s| s == by).expect("a seat");
            let i = seats.iter().position(|s| s == seat).expect("a seat");
            let kp = molt_net::MlsMember::new(&key(*seed), seats[i]).expect("new device").key_package().expect("kp");
            members[at].restore_member(seat, &kp).expect("re-key").0
        })
        .collect();
    (members.remove(0), commits)
}

/// U1: walter drains a re-key, is hard-killed before its ratchet persist,
/// and reopens on the ratchet from before the merge. Whatever arrives
/// first, the seat ends unproven while the loser's old leaf stands.
#[test]
fn a_reopen_on_a_ratchet_older_than_the_merge_proves_nothing_the_contest_undid() {
    for loser_first in [false, true] {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let _guard = rt.enter();
        let b = Builder::new(&["petra", "walter", "dora"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
        let (wm, commits) = rival_rekeys(&[("petra", "dora", 11), ("dora", "petra", 12)]);
        let before = wm.snapshot().expect("the ratchet before the merge");
        let dora_wins = molt_net::commit_digest(&commits[1]) < molt_net::commit_digest(&commits[0]);
        let (lost, won, lost_seat) =
            if dora_wins { (&commits[0], &commits[1], "dora") } else { (&commits[1], &commits[0], "petra") };
        walter.note_restored_block("dora", Some("d1".repeat(32)));
        walter.note_restored_block("petra", Some("p1".repeat(32)));
        walter.snapshot_to_disk();
        let mls = std::sync::Arc::new(std::sync::Mutex::new(wm));
        mls.lock().expect("lock").decrypt(lost).expect("merges the loser");
        walter.drain_rekeys(&mls);
        let anchor = if lost_seat == "dora" { "d1".repeat(32) } else { "p1".repeat(32) };
        assert!(walter.rekeyed_for(lost_seat, &anchor), "proven before the kill");
        let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
        let mls = std::sync::Arc::new(std::sync::Mutex::new(molt_net::MlsMember::restore(&before).expect("restores")));
        let order = if loser_first { [lost, won] } else { [won, lost] };
        for commit in order {
            let _ = mls.lock().expect("lock").decrypt(commit);
            walter.drain_rekeys(&mls);
        }
        assert!(!walter.rekeyed_for(lost_seat, &anchor), "loser_first={loser_first}: unproven");
        assert!(unfinished(&walter, lost_seat), "loser_first={loser_first}: still owed");
    }
}

/// U2: the rewind undoes its merge as one step; what came after stays.
/// The merge ran ahead of R1's block, R1 then consumed its token: rewound,
/// R1 is applied and not re-keyed, so the seat is owed and flagged.
#[test]
fn a_rewind_after_its_token_was_consumed_owes_that_restore() {
    let mut st = owed_seat();
    st.note_rekey_merged("dora");
    applied(&mut st, "a1");
    assert!(!unfinished(&st, "dora"), "the token covered it");
    st.note_rekey_rewound("dora");
    assert!(unfinished(&st, "dora"), "owed again");
    assert!(!proven(&st, "a1"));
}

/// The rewind of a seat is handled before the winner's merge of the same
/// seat, so the winner's merge is the one a later rewind undoes.
#[test]
fn a_rewind_is_handled_before_the_same_seats_winning_merge() {
    let (wm, commits) = rival_rekeys(&[("petra", "dora", 11), ("carol", "dora", 12)]);
    let first_wins = molt_net::commit_digest(&commits[0]) < molt_net::commit_digest(&commits[1]);
    let (lost, won) = if first_wins { (&commits[1], &commits[0]) } else { (&commits[0], &commits[1]) };
    let mut walter = owed_seat();
    applied(&mut walter, "a1");
    let mls = std::sync::Arc::new(std::sync::Mutex::new(wm));
    mls.lock().expect("lock").decrypt(lost).expect("merges the loser");
    walter.drain_rekeys(&mls);
    assert!(proven(&walter, "a1"));
    mls.lock().expect("lock").decrypt(won).expect("the contest");
    walter.drain_rekeys(&mls);
    assert!(proven(&walter, "a1"), "the winner re-keyed it");
    walter.note_rekey_rewound("dora");
    assert!(!proven(&walter, "a1"), "a later rewind undoes the winner's merge");
}

/// F3, the worst case: the re-key that proved the restore is rewound, the
/// block displaced, the old device heard: the returned restore is held,
/// until the re-issued re-key merges.
#[test]
fn a_returned_restore_whose_rekey_was_rewound_is_held() {
    use molt_core::WorkspaceEvent;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (b, mut petra, _, restored) = coordinator_sealed(true);
    petra.note_rekey_rewound("dora");
    hear_dora(&mut petra);
    wire(&mut petra, "walter", 50, WorkspaceEvent::Committed(lower_card_unranked(&b, &restored, &["walter", "dora"])));
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "held");
    petra.rekey_reset("dora");
    petra.drain_held_seals();
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2, "the re-issued re-key lets it seal");
}

/// The rewind's undo survives a hard kill between the merge and the contest.
#[test]
fn a_rekey_rewound_after_a_hard_kill_is_withdrawn() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    open_restore_vote(&mut walter, &b, 5, &"d1".repeat(32));
    seal_card(&mut walter, &b, 5);
    walter.rekey_reset("dora");
    walter.ratchet_queued();
    let restored = walter.chain.blocks[1].clone();
    let card = lower_card_unranked(&b, &restored, &["petra", "dora"]);
    b.push(restored.clone());
    let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    walter.note_rekey_rewound("dora");
    hear_dora(&mut walter);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(card));
    assert_eq!(walter.proposals[&5].state, ProposalState::Proposed, "the card returns");
    let change = walter.proposal_change(5).expect("its change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(2, &change));
    walter.receive_approval(5, "petra", 2, &sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "held");
}

fn owed_seat() -> crate::State {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    chain_signer("walter", &b, b.blocks.clone())
}

/// V1: two merges of one seat before any ratchet persist; a hard kill
/// keeps neither proof on disk.
#[test]
fn two_merges_before_the_ratchet_persist_leave_no_proof_on_disk() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    applied(&mut walter, "a1");
    walter.snapshot_to_disk();
    walter.rekey_reset("dora");
    walter.rekey_reset("dora");
    assert!(proven(&walter, "a1"), "proven in memory");
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    assert!(!proven(&back, "a1"), "not on disk ahead of its ratchet");
    assert!(unfinished(&back, "dora"));
}

/// V2: R1 is owed here; the re-key that merges while R2's card is open
/// may be R2's, so it proves nothing for R1, nor once R2's block applies.
#[test]
fn a_rekey_merging_while_another_card_of_the_seat_is_open_proves_nothing() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    applied(&mut walter, "a1");
    restore_card(&mut walter, &b, 8, &"a2".repeat(32), None);
    walter.note_rekey_merged("dora");
    assert!(!proven(&walter, "a1"));
    applied(&mut walter, "a2");
    assert!(!proven(&walter, "a1") && !proven(&walter, "a2"));
}

/// V2's cost: R1's own re-key merging while an unrelated card of the seat
/// is open proves nothing either - held, the safe side.
#[test]
fn an_unrelated_open_card_withholds_the_proof_of_a_legit_rekey() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    applied(&mut walter, "a1");
    restore_card(&mut walter, &b, 8, &"a9".repeat(32), None);
    walter.note_rekey_merged("dora");
    assert!(!proven(&walter, "a1"), "held");
}

fn applied(st: &mut crate::State, anchor: &str) {
    st.note_restored_block("dora", Some(anchor.repeat(32)));
}

fn proven(st: &crate::State, anchor: &str) -> bool {
    st.rekeyed_for("dora", &anchor.repeat(32))
}

#[test]
fn one_restore_and_its_rekey_prove_its_anchor() {
    let mut st = owed_seat();
    applied(&mut st, "a1");
    st.note_rekey_merged("dora");
    assert!(proven(&st, "a1"));
}

#[test]
fn a_late_rekey_after_an_ambiguous_merge_proves_nothing() {
    let mut st = owed_seat();
    applied(&mut st, "a1");
    applied(&mut st, "a2");
    st.note_rekey_merged("dora");
    applied(&mut st, "a3");
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a1") && !proven(&st, "a2") && !proven(&st, "a3"));
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a3"), "the taint outlives the count");
    applied(&mut st, "a4");
    st.note_rekey_merged("dora");
    assert!(proven(&st, "a4"), "settled at zero, the next restore proves again");
}

#[test]
fn a_restore_re_sealed_before_its_rekey_is_owed_once() {
    let mut st = owed_seat();
    applied(&mut st, "a1");
    applied(&mut st, "a1");
    st.note_rekey_merged("dora");
    assert!(proven(&st, "a1"));
}

#[test]
fn a_displaced_restore_never_re_keyed_keeps_the_seat_ambiguous_until_its_own_restore() {
    let mut st = owed_seat();
    applied(&mut st, "a1");
    applied(&mut st, "a2");
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a2"));
    applied(&mut st, "a3");
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a3"));
    st.note_restored_block("walter", None);
    applied(&mut st, "a5");
    st.note_rekey_merged("dora");
    assert!(proven(&st, "a5"));
}

#[test]
fn a_rekey_merged_before_any_block_neither_underflows_nor_pre_pays() {
    let mut st = owed_seat();
    st.note_rekey_merged("dora");
    st.note_rekey_merged("dora");
    applied(&mut st, "a1");
    assert!(!proven(&st, "a1"));
    applied(&mut st, "a2");
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a2"), "the early merge may have been a2's");
    applied(&mut st, "a3");
    st.note_rekey_merged("dora");
    assert!(proven(&st, "a3"));
}

#[test]
fn a_flag_from_an_older_store_taints_the_seat_on_apply() {
    let mut st = owed_seat();
    st.recovery.unfinished.insert("dora".into());
    applied(&mut st, "a2");
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a2"));
}

#[test]
fn a_flag_from_an_older_store_taints_the_seat_on_load() {
    let mut old = owed_seat().dump();
    old.restore_unfinished = vec!["dora".into()];
    let json = serde_json::to_value(&old).expect("json");
    assert!(json.get("restore_owed").is_none(), "an older file has no such field");
    let mut st = owed_seat();
    st.restore_dump(serde_json::from_value(json).expect("an older file loads"));
    applied(&mut st, "a2");
    st.note_rekey_merged("dora");
    assert!(!proven(&st, "a2"));
}

/// N3: the re-seal of a re-keyed restore consumes the seat's stale tokens,
/// so no later restore of the seat inherits them.
#[test]
fn a_re_seal_with_evidence_consumes_the_seats_tokens() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (_, mut petra, _, restored) = coordinator_sealed(true);
    let ChainChange::Membership { nostr_pk, .. } = &restored.change else { panic!("membership") };
    assert!(petra.rekeyed_for("dora", &nostr_pk.clone().unwrap_or_default()), "evidence");
    petra.recovery.rekey_ahead.insert("dora".into());
    petra.recovery.rekey_ahead_for.insert(("dora".into(), "e1".repeat(32)), false);
    petra.note_restored_block("dora", nostr_pk.clone());
    assert!(!petra.recovery.rekey_ahead.contains("dora"));
    assert!(!petra.recovery.rekey_ahead_for.keys().any(|(m, _)| m == "dora"));
    assert!(!unfinished(&petra, "dora"));
}

/// Judging its OWN returned restore, a device passes only holding the
/// restored anchor's key: the old, never-evicted device stays held.
#[test]
fn only_the_restored_device_passes_its_own_returned_restore() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut dora = chain_signer("dora", &b, b.blocks.clone());
    let sk = [7u8; 32];
    let anchor = molt_net::nostr_pk_for_sk(&sk).expect("pk");
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".into(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(anchor),
        relays: Vec::new(),
        consent: None,
    };
    dora.chain.sealed_restores.push_back((7, change.clone()));
    let device = |sk: [u8; 32]| crate::NostrTransport {
        sk: zeroize::Zeroizing::new(sk.to_vec()),
        relays: Vec::new(),
        rotation_seed: [0; 32],
    };
    assert!(dora.restore_gate_for(7, &change, "dora").is_some(), "no transport key: held");
    dora.nostr = Some(device([9; 32]));
    assert!(dora.restore_gate_for(7, &change, "dora").is_some(), "the old device: held");
    dora.nostr = Some(device(sk));
    assert_eq!(dora.restore_gate_for(7, &change, "dora"), None, "the restored device passes");
}

/// A survivor hard-killed (no closing snapshot) after the seal, its re-key
/// never merged: the device heard may be the old one, so the returned
/// restore stays held.
#[test]
fn a_hard_killed_survivor_without_the_rekey_holds_the_returned_restore() {
    use molt_core::{ProposalState, WorkspaceEvent};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    open_restore_vote(&mut walter, &b, 5, &"d1".repeat(32));
    seal_card(&mut walter, &b, 5);
    let restored = walter.chain.blocks[1].clone();
    let card = lower_card_unranked(&b, &restored, &["petra", "dora"]);
    b.push(restored.clone());
    let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    assert!(unfinished(&walter, "dora"), "the flag reached the disk with the record");
    hear_dora(&mut walter);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(card));
    assert_eq!(walter.proposals[&5].state, ProposalState::Proposed, "the card returns");
    let change = walter.proposal_change(5).expect("its change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(2, &change));
    walter.receive_approval(5, "petra", 2, &sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1, "held");
}

/// The same hard kill AFTER the re-key merged: the evidence survives on
/// disk and the returned restore seals, the device heard.
#[test]
fn a_hard_killed_survivor_with_the_rekey_re_seals_the_returned_restore() {
    use molt_core::WorkspaceEvent;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    open_restore_vote(&mut walter, &b, 5, &"d1".repeat(32));
    seal_card(&mut walter, &b, 5);
    walter.rekey_reset("dora");
    walter.ratchet_queued();
    let restored = walter.chain.blocks[1].clone();
    let card = lower_card_unranked(&b, &restored, &["petra", "dora"]);
    b.push(restored.clone());
    let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    hear_dora(&mut walter);
    wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(card));
    let change = walter.proposal_change(5).expect("its change");
    let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(2, &change));
    walter.receive_approval(5, "petra", 2, &sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2, "re-sealed at 2");
    assert!(!unfinished(&walter, "dora"));
}

/// A restart AFTER the return, nobody re-serving the card: the reopened
/// survivor still holds its change and seals it, the device heard.
#[test]
fn a_returned_restore_re_seals_after_a_restart_while_its_device_is_heard() {
    use molt_core::{ProposalState, WorkspaceEvent};
    for with_snapshot in [true, false] {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let _guard = rt.enter();
        let mut b = Builder::new(&["petra", "walter", "dora"], 2);
        let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
        open_restore_vote(&mut walter, &b, 5, &"d1".repeat(32));
        seal_card(&mut walter, &b, 5);
        walter.rekey_reset("dora");
        walter.ratchet_queued();
        let restored = walter.chain.blocks[1].clone();
        let card = lower_card_unranked(&b, &restored, &["petra", "dora"]);
        wire(&mut walter, "dora", 50, WorkspaceEvent::Committed(card.clone()));
        assert_eq!(walter.proposals[&5].state, ProposalState::Proposed, "the card returns");
        b.push(card);
        let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);
        hear_dora(&mut walter);
        let change = walter.proposal_change(5).expect("its change survives");
        let sig = molt_storage::identity_sign(b.key("petra"), &walter.signing_bytes_at(2, &change));
        walter.receive_approval(5, "petra", 2, &sig);
        assert_eq!(walter.chain.head.as_ref().expect("head").height, 2, "re-sealed at 2 (snapshot={with_snapshot})");
        assert!(!unfinished(&walter, "dora"));
    }
}

/// Gap 17: a Welcome names the seats its epoch re-keyed; only their
/// restores raise no flag on the device it welcomed, across a reopen.
#[test]
fn a_restore_rekeyed_before_the_welcome_raises_no_flag() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let first = b.commit(dora_restore(&b, &"aa".repeat(32)), &["petra", "walter"]);
    assert!(petra.append_committed_block(first.clone()));
    petra.after_block_applied(&first);
    assert!(petra.rekeyed_seats("walter").is_empty(), "dora's old leaf is still in the group");
    petra.rekey_reset("dora");
    let told = petra.rekeyed_seats("walter");
    assert_eq!(told, vec![("dora".to_string(), "aa".repeat(32))]);
    assert!(petra.rekeyed_seats("dora").is_empty(), "never the welcomed seat itself");

    walter.recovery.rekeyed_before_join = told.into_iter().collect();
    walter.note_restored_block("walter", Some("ee".repeat(32)));
    walter.snapshot_to_disk();
    let mut walter = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", true);
    walter.note_restored_block("dora", Some("aa".repeat(32)));
    assert!(!unfinished(&walter, "dora"), "its re-key preceded the Welcome");
    assert!(!walter.rekeyed_for("dora", &"aa".repeat(32)), "no C.10 proof on another seat's word");
    walter.note_restored_block("dora", Some("bb".repeat(32)));
    assert!(unfinished(&walter, "dora"), "a later restore owes its own re-key");
}

/// The Welcome's list is another device's word: one well-formed anchor per
/// other roster seat is kept.
#[test]
fn a_welcomes_rekeyed_list_keeps_one_anchor_per_other_seat() {
    let roster = ["petra", "walter", "dora"].map(str::to_string);
    let key = |i| Builder::seat_keys(i).1;
    let told = |list: &[(&str, String)]| {
        let list = list.iter().map(|(m, a)| ((*m).to_string(), a.clone())).collect();
        crate::net::recovery::told_rekeyed(list, &roster, "walter")
    };
    let kept = told(&[
        ("walter", key(1)),
        ("zoe", key(2)),
        ("petra", String::new()),
        ("petra", "zz".repeat(32)),
        ("petra", key(3).to_uppercase()),
        ("dora", key(4)),
        ("dora", key(5)),
    ]);
    assert_eq!(kept.into_iter().collect::<Vec<_>>(), vec![("dora".to_string(), key(4))]);
}

/// The outbox is woken by what reached the disk, not by what was queued:
/// a message the disk took late leaves without a further one.
#[test]
fn the_outbox_wakes_when_the_log_grew() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut petra, _walter, _mls, _tmp, _dir) = rekeying_coordinator(&b);
    let handle = petra.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking());
    let mut woken = petra.group_net.as_ref().expect("group")._wakeup.subscribe();
    woken.mark_unchanged();
    handle.__seam().disk_full.store(true, SeqCst);
    let me = petra.member();
    let one = molt_core::ChatMessage::text(molt_core::MessageId([1; 16]), "petra", "one".to_string(), 1_751_000_000);
    let env = petra.make_env(me, molt_core::WorkspaceEvent::Chat(one));
    let seq = env.seq;
    petra.record(env);
    assert!(!handle.flush_blocking());
    assert!(!woken.has_changed().expect("open"), "nothing new to read");
    handle.__seam().disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    assert!(woken.has_changed().expect("open"));
    assert_eq!(*woken.borrow_and_update(), seq);
}

/// A rebuilt transport claims only what the disk holds, too; the rest
/// follows once it does.
#[test]
fn a_rebuilt_transport_claims_only_what_is_synced() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut petra, _walter, _mls, _tmp, _dir) = rekeying_coordinator(&b);
    let handle = petra.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking());
    handle.__seam().disk_full.store(true, SeqCst);
    let env = petra.make_env("walter".to_string(), WorkspaceEvent::chain_request(1, Vec::new()));
    petra.record(env);
    let mut window = molt_core::AcceptedWindow::default();
    assert!(window.accept(7));
    petra.delivery.accepted.insert("walter".to_string(), window);
    petra.rebuild_group_net_for_test();
    let queued = |st: &crate::State| st.group_net.as_ref().expect("group").handle.__queued_ack().expect("a sheet");
    assert!(queued(&petra).claims.is_empty(), "it only speaks");
    let now = petra.presence_now();
    petra.flush_due_acks(now);
    assert!(queued(&petra).claims.is_empty(), "still not on disk");
    handle.__seam().disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    petra.flush_due_acks(now);
    assert_eq!(queued(&petra).claims.get("walter").map(|w| w.high), Some(7));
}

/// An own re-key that won a contest is not echoed before the disk holds it.
#[test]
fn an_own_winner_is_echoed_only_from_the_disk() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, walter, mls, _tmp, _dir) = rekeying_coordinator(&b);
    let handle = coord.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking());
    handle.__seam().disk_full.store(true, SeqCst);
    coord.coordinator_rekey("dora", 1);
    let own = molt_net::commit_digest(&coord.recovery.rekey_welcomes[0].commit);
    let at = walter.snapshot().expect("snapshot");
    let loser = std::iter::repeat_with(|| {
        let mut w = molt_net::MlsMember::restore(&at).expect("restore");
        let dora = molt_net::MlsMember::new(b.key("dora"), "dora").expect("dora").key_package().expect("kp");
        w.restore_member("dora", &dora).expect("re-key").0
    })
    .find(|c| molt_net::commit_digest(c) > own)
    .expect("endless");
    mls.lock().expect("mls").decrypt(&loser).expect("judged");
    let echoes = || mls.lock().expect("mls").take_echoes().len();
    assert_eq!(echoes(), 0, "not on disk");
    coord.cmd_net_delivery_tick().expect("tick");
    assert_eq!(echoes(), 0, "still not");
    handle.__seam().disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    coord.cmd_net_delivery_tick().expect("tick");
    assert_eq!(echoes(), 1);
}

/// A release the disk refused is taken back there as well: the request it
/// would be re-keyed from again is kept.
#[test]
fn a_refused_release_keeps_the_request_on_disk() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut coord, _walter, _mls, _tmp, dir, _card) = sealed_coordinator(&mut b, true);
    let commit = molt_net::commit_digest(&coord.recovery.rekey_welcomes[0].commit);
    let kept = coord.recovery.relinkable.get("dora").expect("marker").key_package.clone();
    assert!(!kept.is_empty());
    let handle = coord.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking());
    handle.__seam().state_fails.store(1000, SeqCst);
    assert!(coord.cmd_net_welcome_release("dora", &commit).is_err());
    assert_eq!(coord.recovery.relinkable.get("dora").expect("marker").key_package, kept);
    handle.__seam().state_fails.store(0, SeqCst);
    assert!(handle.flush_blocking());
    coord.group_net = None;
    coord.active = None;
    handle.close(None);
    let (_ws, loaded) = molt_storage::open_workspace(&dir).expect("opens");
    let runs = loaded.snapshot.expect("a snapshot").state.sealed_runs;
    assert_eq!(runs.iter().map(|r| r.key_package.as_str()).collect::<Vec<_>>(), [kept.as_str()]);
}

/// The group's frames are for its own workspace: one still queued when
/// another opens is refused there.
#[test]
fn a_queued_delivery_does_not_change_the_workspace() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut petra, _walter, _mls, _tmp, _dir) = rekeying_coordinator(&b);
    let own = petra.active.as_ref().expect("stored").id.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let sink = petra.group_sink(own.clone()).on(tx.downgrade());
    let env = molt_core::EventEnvelope { seq: 1, prev_seq: 0, ts: 1, by: "walter".to_string(), body: WorkspaceEvent::chain_request(1, Vec::new()) };
    let sent = tokio::spawn(async move { molt_net::supervisor::EngineSink::deliver(&sink, &"walter".to_string(), env).await });
    let queued = rt.block_on(rx.recv()).expect("queued");
    assert_eq!(queued.storage, Some(own));
    // sealed, not yet the session's workspace
    petra.session.active_workspace.clear();
    assert!(petra.may_store(queued.storage.as_ref()));
    if let Some(a) = petra.active.as_mut() {
        a.id = "another".to_string();
    }
    assert!(!petra.may_store(queued.storage.as_ref()));
    petra.active = None;
    assert!(!petra.may_store(queued.storage.as_ref()));
    drop(queued);
    let _ = rt.block_on(sent);
}

#[tokio::test]
async fn disk_wait_preserves_loopback_rekey_before_commit() {
    let (mut b, pending, card) = nostr_coordinator_with_dora_pending(&Builder::seat_keys(7).1);
    let (mut st, _tmp, dir) = crate::tests::stored_chain_signer(&b, "petra", &["petra", "walter", "dora"]);
    st.recovery.pending = pending.recovery.pending;
    let mut group = molt_net::MlsMember::new(b.key("petra"), "petra").expect("seat");
    group.create_group().expect("group");
    let peer = molt_net::MlsMember::new(b.key("dora"), "dora").expect("peer");
    group.add_members(&[peer.key_package().expect("kp")]).expect("add");
    let link = serde_json::from_value(serde_json::json!({"member":"dora","snd_server":"","snd_queue":"01",
        "rcv_queue":"02","snd_wrap":"00".repeat(32),"rcv_wrap":"01".repeat(32)})).expect("link");
    st.net = st.build_real_net_shared(molt_net::LoopbackHub::calm().transport(), &[link], std::sync::Arc::new(std::sync::Mutex::new(group)));
    st.adopt_committed_block(b.commit(card, &["petra", "walter"]), 700);
    st.teardown_net();
    st.close_active_storage();
    let (ws, _) = molt_storage::open_workspace(&dir).expect("workspace");
    let log = ws.read_log_from(1).expect("log");
    let rekey = log.iter().position(|e| matches!(e.body, WorkspaceEvent::MlsCommit { .. })).expect("rekey");
    let seal = log.iter().position(|e| matches!(e.body, WorkspaceEvent::Committed(_))).expect("seal");
    assert!(rekey < seal, "{rekey} before {seal}");
}
