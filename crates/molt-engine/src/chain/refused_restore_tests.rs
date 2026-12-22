// SPDX-License-Identifier: GPL-3.0-or-later

//! A restore consent whose card was withdrawn or declined is no longer
//! signed automatically: it returns as a card a person approves.

use molt_core::{MembershipOp, ProposalId, ProposalState, WorkspaceEvent};

use super::membership_tests::heard;
use super::test_support::*;

const NOW: u64 = 10_000;

/// Sorted seats [dora, erika, petra, walter]: petra mints ids 3 mod 4,
/// erika 2 mod 4.
fn four() -> Builder {
    Builder::new(&["petra", "walter", "dora", "erika"], 3)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

fn npk(n: u8) -> String {
    molt_net::nostr_pk_for_sk(&[n; 32]).expect("npk")
}

/// The card frame `id` of dora's restore to the device `n`.
fn card(b: &Builder, id: u64, n: u8) -> WorkspaceEvent {
    WorkspaceEvent::MembershipProposed {
        id: ProposalId(id),
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(npk(n)),
        relays: Vec::new(),
        consent: Some(consent_v2_for(b, "dora", &npk(n), &[], 0, &"cc".repeat(32))),
    }
}

fn withdrawn(id: u64) -> WorkspaceEvent {
    WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "petra".to_string() }
}

fn declined(id: u64, by: &str) -> WorkspaceEvent {
    WorkspaceEvent::Declined { id: ProposalId(id), by: by.to_string(), hash: String::new() }
}

fn signed(st: &crate::State, id: u64) -> bool {
    let me = st.member();
    st.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|a| a.member == me))
}

fn open(st: &crate::State, id: u64) -> bool {
    st.proposals.get(&id).is_some_and(|p| p.state == ProposalState::Proposed) && st.chain.proposal_changes.contains_key(&id)
}

/// walter, dora heard just now: her restores are held.
fn holding(b: &Builder) -> crate::State {
    let mut st = genesis_seat("walter", b, b.blocks.clone());
    heard(&mut st, "dora", NOW - 10, NOW);
    st
}

/// dora silent long enough: what was held is signed.
fn release(st: &mut crate::State) {
    st.presence.clock_override = Some(NOW + 1_000);
    st.retry_held_restore_approvals();
}

#[test]
fn a_withdrawn_restore_that_returns_waits_for_a_person() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = holding(&b);
    wire(&mut st, "petra", 1, card(&b, 7, 1));
    wire(&mut st, "petra", 2, withdrawn(7));
    release(&mut st);
    wire(&mut st, "erika", 1, card(&b, 10, 1));
    release(&mut st);
    st.sweep_consented_restores();
    assert!(open(&st, 10), "the card is open to a vote");
    assert!(!signed(&st, 10), "not signed automatically");
    st.cmd_approve(ProposalId(10), None).expect("a person approves");
    assert!(signed(&st, 10));
    // a new recovery brings a fresh consent
    wire(&mut st, "petra", 3, card(&b, 11, 2));
    assert!(signed(&st, 11), "a fresh consent is signed as before");
}

/// The withdrawal ahead of its card names the consent once the card is here.
#[test]
fn a_withdrawal_ahead_of_its_card_counts_too() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = genesis_seat("walter", &b, b.blocks.clone());
    wire(&mut st, "petra", 1, withdrawn(7));
    wire(&mut st, "petra", 2, card(&b, 7, 1));
    wire(&mut st, "erika", 1, card(&b, 10, 1));
    assert!(open(&st, 10) && !signed(&st, 10));
}

/// A second open card with the same consent loses its automatic approval
/// when the first is withdrawn.
#[test]
fn a_withdrawal_covers_an_open_twin_of_the_card() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = holding(&b);
    wire(&mut st, "petra", 1, card(&b, 7, 1));
    wire(&mut st, "erika", 1, card(&b, 10, 1));
    wire(&mut st, "petra", 2, withdrawn(7));
    release(&mut st);
    assert!(open(&st, 10) && !signed(&st, 10));
}

#[test]
fn a_declined_restore_that_returns_waits_for_a_person() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    // this seat's own no
    let mut st = holding(&b);
    wire(&mut st, "petra", 1, card(&b, 7, 1));
    st.cmd_decline(ProposalId(7), None).expect("decline");
    release(&mut st);
    wire(&mut st, "erika", 1, card(&b, 10, 1));
    assert!(open(&st, 10) && !signed(&st, 10), "declined here");
    // rejected by the others
    let mut st = holding(&b);
    wire(&mut st, "petra", 1, card(&b, 7, 1));
    wire(&mut st, "erika", 1, declined(7, "erika"));
    wire(&mut st, "petra", 2, declined(7, "petra"));
    assert_eq!(st.proposals.get(&7).map(|p| p.state), Some(ProposalState::Rejected));
    release(&mut st);
    wire(&mut st, "erika", 2, card(&b, 10, 1));
    assert!(open(&st, 10) && !signed(&st, 10), "rejected by the vote");
}

/// The rule outlives a restart, from the snapshot and from the log alone.
#[test]
fn a_refused_consent_is_known_after_a_restart() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let roster = ["petra", "walter", "dora", "erika"];
    for with_snapshot in [false, true] {
        for by_vote in [false, true] {
            let (mut st, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &roster);
            heard(&mut st, "dora", NOW - 10, NOW);
            wire(&mut st, "petra", 1, card(&b, 7, 1));
            if by_vote {
                st.cmd_decline(ProposalId(7), None).expect("decline");
            } else {
                wire(&mut st, "petra", 2, withdrawn(7));
            }
            let mut back = crate::tests::reopen_chain_signer(st, &dir, &b, "walter", with_snapshot);
            wire(&mut back, "erika", 1, card(&b, 10, 1));
            assert!(open(&back, 10), "with_snapshot={with_snapshot} by_vote={by_vote}");
            assert!(!signed(&back, 10), "with_snapshot={with_snapshot} by_vote={by_vote}");
            wire(&mut back, "petra", 3, card(&b, 11, 2));
            assert!(signed(&back, 11), "a fresh consent: with_snapshot={with_snapshot} by_vote={by_vote}");
        }
    }
}

/// Nobody withdrew or declined: the card served again, the same consent
/// under another seat's id and a moved head all stay automatic.
#[test]
fn an_honest_repost_stays_automatic() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut b = four();
    let mut st = holding(&b);
    wire(&mut st, "petra", 1, card(&b, 7, 1));
    wire(&mut st, "erika", 1, card(&b, 7, 1));
    wire(&mut st, "erika", 2, card(&b, 10, 1));
    release(&mut st);
    assert!(signed(&st, 7) && signed(&st, 10));
    b.commit_applied(500, &["petra", "walter", "erika"]);
    st.receive_block(b.blocks[1].clone());
    let height = |id: u64| st.chain.pending_sigs.get(&id).map(|p| p.height);
    assert_eq!((height(7), signed(&st, 7)), (Some(2), true), "signed again at the new head");
}

/// One other seat's no is its own voice: the open card stays automatic.
#[test]
fn another_seats_single_decline_binds_only_that_seat() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = holding(&b);
    wire(&mut st, "petra", 1, card(&b, 7, 1));
    wire(&mut st, "erika", 1, declined(7, "erika"));
    release(&mut st);
    assert!(signed(&st, 7));
}

/// The coordinator co-signs the retry on its link: the request it verified
/// carries a fresh seat proof.
#[test]
fn a_coordinator_signs_the_retry_it_verified() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = genesis_seat("petra", &b, b.blocks.clone());
    let ticket = "11".repeat(16);
    let consent = consent_v2_for(&b, "dora", &npk(1), &[], 0, &"cc".repeat(32));
    let mut ids = Vec::new();
    for _ in 0..2 {
        let kp = kp_hex_for(&b, "dora");
        let proof = crate::make_seat_proof(b.key("dora"), &ticket, &kp, &b.republic_id, &npk(1), &[]);
        let id = st
            .verify_and_propose_restore("dora", &b.pk("dora"), &kp, &ticket, &proof, &npk(1), &[], &consent, "")
            .expect("proposed");
        assert!(open(&st, id) && signed(&st, id));
        ids.push((id, molt_net::invite::recover_attempt_id(&kp)));
        if ids.len() == 1 {
            assert!(st.withdraw_restore("dora", &ids[0].1, &npk(1)), "withdrawn");
        }
    }
    assert!(!open(&st, ids[0].0) && ids[0].0 != ids[1].0, "a new card");
}

/// Only a consent the seat itself signed takes a place in the bounded list.
#[test]
fn an_unsigned_consent_is_never_kept() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = holding(&b);
    let mut frame = card(&b, 7, 1);
    if let WorkspaceEvent::MembershipProposed { nostr_pk, .. } = &mut frame {
        *nostr_pk = Some(npk(2));
    }
    wire(&mut st, "petra", 1, frame);
    wire(&mut st, "petra", 2, withdrawn(7));
    assert!(st.recovery.restore_cards.is_empty() && st.recovery.refused_restores.is_empty());
}

/// Refused consents are bounded per seat and leave once their window has
/// passed; a snapshot of an older build loads with none.
#[test]
fn refused_consents_are_bounded_and_age_out() {
    let rt = runtime();
    let _guard = rt.enter();
    let b = four();
    let mut st = genesis_seat("walter", &b, b.blocks.clone());
    st.recovery.refused_restores.push(("erika".to_string(), "v2:0:ab:cd".to_string()));
    let consent = |n: u64| format!("v2:{n}:ab:{n:04x}");
    for n in 0..100u64 {
        st.proposals.insert(n, molt_core::ProposalRecord::new(molt_core::Surface::Organization, serde_json::json!({}), String::new()));
        st.note_restore_consent(n, "dora", &consent(n));
        st.refuse_restore_consent(n);
    }
    let kept: Vec<&String> = st.recovery.refused_restores.iter().filter(|(m, _)| m == "dora").map(|(_, c)| c).collect();
    assert_eq!((kept.len(), kept.last()), (64, Some(&&consent(99))), "the newest of the seat");
    assert_eq!(st.recovery.refused_restores.len(), 65, "another seat's stays");
    let dump = st.dump();
    assert_eq!(dump.refused_restores.len(), 65);
    let mut json = serde_json::to_value(&dump).expect("json");
    let fields = json.as_object_mut().expect("an object");
    fields.remove("refused_restores");
    fields.remove("restore_cards");
    let older: molt_core::EngineStateDump = serde_json::from_value(json).expect("an older snapshot loads");
    assert!(older.refused_restores.is_empty() && older.restore_cards.is_empty());

    st.recovery.refused_restores = vec![("dora".to_string(), consent(0)), ("dora".to_string(), consent(50))];
    if let Some(h) = st.chain.head.as_mut() {
        h.height = molt_core::chain::RESTORE_CONSENT_WINDOW;
    }
    st.sweep_consented_restores();
    assert_eq!(st.recovery.refused_restores, vec![("dora".to_string(), consent(50))], "past its window");
}
