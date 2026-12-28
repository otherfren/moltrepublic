// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use super::test_support::*;
use super::*;
use molt_core::{HeightHash, TurnFrame};
use serde_json::json;

const SEATS: [&str; 3] = ["a", "b", "c"];
const HIGH: u64 = 1_000_000_000_000;

async fn at(st: &mut State, seconds: u64) {
    let wall = 1_000 + seconds;
    tokio::time::advance(Duration::from_secs(wall - st.presence_now())).await;
    st.presence.clock_override = Some(wall);
}

fn seat(b: &Builder, name: &str) -> State {
    let mut st = genesis_seat(name, b, b.blocks.clone());
    st.presence.clock_override = Some(1_000);
    st
}

fn report(height: u64) -> WorkspaceEvent {
    WorkspaceEvent::chain_request(height + 1, vec![HeightHash { height, hash: "ee".repeat(32) }])
}

fn ask(st: &mut State) -> u64 {
    let start = st.chain.lock.outbox.len();
    st.chain_heal_tick();
    st.chain.lock.outbox[start..].iter().find_map(|e| {
        matches!(e.body, WorkspaceEvent::ChainRequest { turn: Some(TurnFrame::Ask { .. }), .. }).then_some(e.seq)
    }).expect("a new turn ask on this tick")
}

fn answer(st: &mut State, from: &str, seq: u64, request: u64, known: Vec<HeightHash>) {
    let height = st.chain.head.as_ref().expect("head").height + 1;
    let turn = Some(TurnFrame::Answer { asker: st.member(), seq: request, height, sealing: false });
    wire(st, from, seq, WorkspaceEvent::ChainRequest {
        from_height: height + 1, known, turn, held_final: None, final_by_link: false,
    });
}

fn level(st: &mut State, from: &str, seq: u64, request: u64) {
    let known = st.known_heads();
    answer(st, from, seq, request, known);
}

fn card(st: &mut State, id: u64) {
    st.receive_proposed(id, Surface::Memory, json!({"op":"add_note", "id":id}), "b");
}

fn sign(st: &mut State, b: &Builder, id: u64, who: &str) {
    let bytes = st.signing_bytes_at(1, &st.proposal_change(id).expect("card"));
    st.receive_approval(id, who, 1, &molt_storage::identity_sign(b.key(who), &bytes));
}

#[tokio::test(start_paused = true)]
async fn one_budget_per_seat_across_sources_and_heights() {
    let b = Builder::new(&SEATS, 2);
    for first in [1, HIGH] {
        let refusal = |head| WorkspaceEvent::VoteRefused {
            id: ProposalId(7), voter: "a".into(), height: 1, head, reason: String::new(),
        };
        let cut = |upto| WorkspaceEvent::CheckpointProposed {
            id: ProposalId(8), upto, state_hash: "ab".repeat(32), folded: false,
        };
        for source in [report(first), refusal(first), cut(first)] {
            let mut st = seat(&b, "a");
            card(&mut st, 7);
            wire(&mut st, "c", 1, source);
            let request = ask(&mut st);
            level(&mut st, "b", 1, request);
            at(&mut st, 19).await;
            wire(&mut st, "c", 2, report(1));
            wire(&mut st, "c", 3, refusal(1));
            wire(&mut st, "c", 4, cut(HIGH + 1));
            assert!(st.cmd_approve(ProposalId(7), None).is_err());
            assert!(st.cmd_decline(ProposalId(7), None).is_err());
            at(&mut st, 20).await;
            st.cmd_decline(ProposalId(7), None).expect("may decline");
            assert_eq!(st.chain_sync().ahead_height, HIGH + 1, "raw diagnosis");
            st.chain_heal_tick();
            assert_eq!(st.chain.catchup_from, None, "retired even with c heard");
            assert!(!st.chain_behind());
            wire(&mut st, "c", 5, report(1));
            card(&mut st, 9);
            st.cmd_approve(ProposalId(9), None).expect("may approve");
            sign(&mut st, &b, 9, "b");
            assert_eq!(st.chain.blocks.len(), 2, "sealed");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_current_answer_needs_our_request_and_full_head_and_expires() {
    let mut b = Builder::new(&SEATS, 2);
    let mut rival = b.clone();
    b.commit_applied(2, &["a", "b"]);
    rival.commit_applied(3, &["b", "c"]);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(2));
    let request = ask(&mut st);
    at(&mut st, 20).await;
    assert!(st.chain_behind(), "offline");
    let known = st.known_heads();
    wire(&mut st, "b", 1, WorkspaceEvent::chain_request(2, known));
    level(&mut st, "b", 2, request + 1);
    assert!(st.chain_behind(), "a backlog and an unrelated answer");
    answer(&mut st, "b", 4, request, seat(&rival, "b").known_heads());
    level(&mut st, "b", 3, request);
    assert!(st.chain_behind(), "a rival and an older answer");
    level(&mut st, "b", 5, request);
    assert!(!st.chain_behind(), "a quorum on this branch");
    st.delivery.chain_advertised.insert("b".into(), 6);
    assert!(st.chain_behind(), "a newer frame is known");
    level(&mut st, "b", 6, request);
    assert!(!st.chain_behind());
    at(&mut st, 61).await;
    level(&mut st, "b", 7, request);
    assert!(st.chain_behind(), "even a late delivery cannot refresh an expired ask");
    let next = ask(&mut st);
    assert_ne!(request, next, "fetching continues");
    level(&mut st, "b", 8, next);
    assert!(!st.chain_behind());
}

#[tokio::test(start_paused = true)]
async fn two_higher_seats_override_even_a_matching_majority() {
    let b = Builder::new(&["a", "b", "c", "d", "e"], 3);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(HIGH));
    let request = ask(&mut st);
    level(&mut st, "b", 1, request);
    at(&mut st, 20).await;
    assert!(st.chain_behind(), "two of five");
    level(&mut st, "d", 1, request);
    assert!(!st.chain_behind(), "three of five");
    wire(&mut st, "e", 1, report(1));
    assert!(st.chain_behind(), "two report higher, even at different heights");
    at(&mut st, 200).await;
    let known = st.known_heads();
    wire(&mut st, "e", 2, WorkspaceEvent::chain_request(1, known));
    assert!(st.chain_behind(), "the old majority has expired");
    let next = ask(&mut st);
    level(&mut st, "b", 2, next);
    level(&mut st, "d", 2, next);
    assert!(!st.chain_behind(), "the fresh majority counts");
    wire(&mut st, "e", 3, report(1));
    assert!(st.chain_behind(), "two higher seats override the fresh majority");
}

#[tokio::test(start_paused = true)]
async fn a_proposer_waits_unsigned_and_resumes_without_a_head_move() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(1));
    let request = ask(&mut st);
    let id = propose(&mut st, Surface::Memory, json!({"op":"add_note", "title":"x"}));
    assert!(st.approves(id) && !st.own_signature_stands(id), "stance only");
    sign(&mut st, &b, id, "b");
    level(&mut st, "b", 1, request);
    at(&mut st, 19).await;
    st.drain_held_seals();
    assert_eq!(st.chain.blocks.len(), 1);
    at(&mut st, 20).await;
    st.drain_held_seals();
    assert_eq!(st.chain.blocks.len(), 2, "signed and sealed");
}

#[test]
fn an_intermediate_block_cannot_trigger_a_stale_resign() {
    let mut b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    let id = propose(&mut st, Surface::Memory, json!({"op":"add_note", "title":"x"}));
    assert!(st.own_signature_stands(id));
    wire(&mut st, "c", 1, report(2));
    b.commit_applied(7, &["b", "c"]);
    b.commit_applied(8, &["b", "c"]);
    wire(&mut st, "b", 1, WorkspaceEvent::Committed(b.blocks[1].clone()));
    assert!(!st.own_signature_stands(id), "still behind");
    wire(&mut st, "b", 2, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert!(st.own_signature_stands(id), "re-signed at the true head");
}

#[tokio::test(start_paused = true)]
async fn a_real_gap_wins_before_or_after_release_even_if_its_sender_reports_lower() {
    let mut b = Builder::new(&SEATS, 2);
    let genesis = b.clone();
    b.commit_applied(1, &["b", "c"]);
    b.commit_applied(2, &["b", "c"]);
    for seconds in [19, 21] {
        let mut st = seat(&genesis, "a");
        wire(&mut st, "c", 1, report(2));
        let request = ask(&mut st);
        level(&mut st, "b", 1, request);
        at(&mut st, seconds).await;
        assert_eq!(st.chain_behind(), seconds < 20);
        wire(&mut st, "c", 2, WorkspaceEvent::Committed(b.blocks[2].clone()));
        level(&mut st, "c", 3, request);
        at(&mut st, 40).await;
        card(&mut st, 9);
        st.cmd_approve(ProposalId(9), None).expect_err("the verified gap remains");
        wire(&mut st, "b", 2, WorkspaceEvent::Committed(b.blocks[1].clone()));
        assert_eq!(st.chain.blocks, b.blocks);
        st.cmd_approve(ProposalId(9), None).expect("gap filled");
    }
}

#[tokio::test(start_paused = true)]
async fn a_truthful_late_block_rebases_a_vote_already_cast() {
    let mut b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    card(&mut st, 9);
    wire(&mut st, "c", 1, report(1));
    let request = ask(&mut st);
    level(&mut st, "b", 1, request);
    at(&mut st, 20).await;
    st.cmd_approve(ProposalId(9), None).expect("voted at one");
    assert_eq!(st.chain.pending_sigs[&9].height, 1);
    b.commit_applied(1, &["b", "c"]);
    at(&mut st, 21).await;
    wire(&mut st, "c", 2, WorkspaceEvent::Committed(b.blocks[1].clone()));
    assert_eq!(st.chain.pending_sigs[&9].height, 2);
    assert!(st.own_signature_stands(9));
}

#[tokio::test(start_paused = true)]
async fn a_discounted_report_no_longer_parks_far_votes_or_holds_a_ready_seal() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(HIGH));
    let request = ask(&mut st);
    level(&mut st, "b", 1, request);
    assert!(!st.receive_approval(11, "b", 5, &"ab".repeat(64)));
    card(&mut st, 9);
    sign(&mut st, &b, 9, "b");
    sign(&mut st, &b, 9, "c");
    assert_eq!(st.chain.blocks.len(), 1);
    at(&mut st, 20).await;
    assert!(st.receive_approval(12, "b", 5, &"ab".repeat(64)), "no longer behind");
    st.drain_held_seals();
    assert!(st.chain.future_approvals.is_empty());
    assert_eq!(st.chain.blocks.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn current_turn_frames_confirm_and_fetch_a_missing_block_with_older_build_labels() {
    let b = Builder::new(&SEATS, 2);
    for build in ["0.2.1", "0.2.2", "0.2.3"] {
        let mut st = seat(&b, "a");
        st.note_seat_build(&"b".into(), build);
        wire(&mut st, "c", 1, report(HIGH));
        let request = ask(&mut st);
        let sent = st.chain.lock.outbox.iter().find(|e| e.seq == request).expect("sent");
        let body = serde_json::to_value(&sent.body).expect("request");
        assert_eq!(body, json!({"type":"chain_request", "from_height":0, "known":st.known_heads(),
            "turn":{"kind":"ask","height":1}}));
        let mut other = seat(&b, "b");
        wire(&mut other, "a", request, sent.body.clone());
        let reply = other.chain.lock.outbox.iter().find(|e| matches!(e.body, WorkspaceEvent::ChainRequest {
            turn: Some(TurnFrame::Answer { .. }), ..
        })).expect("existing answer");
        wire(&mut st, "b", reply.seq, reply.body.clone());
        at(&mut st, 20).await;
        assert!(!st.chain_behind());
        assert!(st.chain.turn_wait.is_none(), "no sealer permission");

        let mut ahead = b.clone();
        ahead.commit_applied(7, &["b", "c"]);
        wire(&mut other, "c", 1, WorkspaceEvent::Committed(ahead.blocks[1].clone()));
        at(&mut st, 30).await;
        let refresh = ask(&mut st);
        let sent = st.chain.lock.outbox.iter().find(|e| e.seq == refresh).expect("refresh");
        let start = other.chain.lock.outbox.len();
        wire(&mut other, "a", refresh, sent.body.clone());
        for env in &other.chain.lock.outbox[start..] {
            wire(&mut st, "b", env.seq, env.body.clone());
        }
        assert_eq!(st.chain.blocks.len(), 2, "the missing block was served");
        assert_eq!(st.chain.blocks, ahead.blocks);
    }
}

#[tokio::test(start_paused = true)]
async fn device_changes_and_restart_require_new_evidence() {
    let b = Builder::new(&SEATS, 2);
    let (mut st, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    st.presence.clock_override = Some(1_000);
    wire(&mut st, "c", 1, report(1));
    let first = ask(&mut st);
    level(&mut st, "b", 1, first);
    at(&mut st, 20).await;
    assert!(!st.chain_behind());
    st.reset_peer_accept_window(&"b".into());
    level(&mut st, "b", 1, first);
    assert!(st.chain_behind(), "previous device");
    let next = ask(&mut st);
    level(&mut st, "b", 2, next);
    assert!(!st.chain_behind());
    st.reset_peer_accept_window(&"c".into());
    wire(&mut st, "c", 1, report(1));
    let fresh = ask(&mut st);
    level(&mut st, "b", 3, fresh);
    at(&mut st, 39).await;
    assert!(st.chain_behind(), "a new claimant");
    at(&mut st, 40).await;
    assert!(!st.chain_behind());
    let mut back = crate::tests::reopen_chain_signer(st, &dir, &b, "a", true);
    back.presence.clock_override = Some(1_041);
    wire(&mut back, "c", 2, report(1));
    let reopened = ask(&mut back);
    level(&mut back, "b", 4, reopened);
    at(&mut back, 60).await;
    assert!(back.chain_behind());
    at(&mut back, 61).await;
    assert!(!back.chain_behind());
}

#[tokio::test(start_paused = true)]
async fn a_same_height_swap_starts_over_and_rejects_the_old_answer() {
    let mut b = Builder::new(&SEATS, 2);
    let mut other = b.clone();
    b.commit_applied(2, &["a", "b"]);
    other.commit_applied(3, &["b", "c"]);
    if b.head_hash < other.head_hash {
        std::mem::swap(&mut b, &mut other);
    }
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(2));
    let old = ask(&mut st);
    level(&mut st, "b", 1, old);
    at(&mut st, 20).await;
    assert!(!st.chain_behind());
    wire(&mut st, "b", 2, WorkspaceEvent::Committed(other.blocks[1].clone()));
    assert_eq!(st.chain.blocks, other.blocks);
    let new = ask(&mut st);
    assert_ne!(old, new);
    level(&mut st, "b", 3, old);
    at(&mut st, 40).await;
    assert!(st.chain_behind());
    level(&mut st, "b", 4, new);
    assert!(!st.chain_behind());
}

#[tokio::test(start_paused = true)]
async fn a_discount_never_replaces_a_lost_final_block() {
    let b = Builder::new_with_features(&SEATS, 2, &["memory", molt_core::chain::FINAL_HOLD_FEATURE], false);
    let mut st = seat(&b, "a");
    *st.final_reached.borrow_mut() = Some((1, "ff".repeat(32)));
    wire(&mut st, "c", 1, report(1));
    let request = ask(&mut st);
    level(&mut st, "b", 1, request);
    at(&mut st, 20).await;
    card(&mut st, 7);
    st.cmd_approve(ProposalId(7), None).expect("may vote");
    sign(&mut st, &b, 7, "b");
    assert_eq!(st.chain.blocks.len(), 1);
    assert!(st.chain.seal_held.contains(&7));
    assert_ne!(st.chain.lost_final_since, 0);
}

#[tokio::test(start_paused = true)]
async fn a_signed_height_outside_the_buffer_still_holds() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(HIGH));
    let request = ask(&mut st);
    level(&mut st, "b", 1, request);
    at(&mut st, 21).await;
    assert!(!st.chain_behind());
    let change = ChainChange::Applied { proposal_id: 8, surface: Surface::Memory, payload: json!({}) };
    let block = b.seal(5_000, change, &["b", "c"]);
    wire(&mut st, "c", 2, WorkspaceEvent::Committed(block));
    assert!(st.chain.pending_blocks.is_empty());
    assert!(st.chain_behind(), "the buffer limit cannot undo threshold evidence");
}

#[tokio::test(start_paused = true)]
async fn a_fresh_claimant_gets_no_vote_from_its_own_old_answer() {
    let b = Builder::new(&["a", "b", "c", "d"], 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(1));
    let request = ask(&mut st);
    level(&mut st, "b", 1, request);
    at(&mut st, 20).await;
    assert!(st.chain_behind(), "a legacy threshold of two is no majority");
    level(&mut st, "d", 1, request);
    assert!(!st.chain_behind());
    wire(&mut st, "b", 2, report(1));
    level(&mut st, "c", 2, request);
    at(&mut st, 40).await;
    assert!(st.chain_behind(), "answers before b's first claim are stale");
    let fresh = ask(&mut st);
    level(&mut st, "d", 2, fresh);
    level(&mut st, "c", 3, fresh);
    assert!(!st.chain_behind());
    wire(&mut st, "d", 3, report(1));
    level(&mut st, "b", 3, fresh);
    at(&mut st, 60).await;
    assert!(st.chain_behind(), "an ask earlier in the very same second predates d's claim");
    let last = ask(&mut st);
    level(&mut st, "b", 4, last);
    assert!(st.chain_behind(), "d cannot be both reporter and supporter");
    level(&mut st, "c", 4, last);
    assert!(!st.chain_behind());
}

fn signed_gap(st: &mut State, b: &Builder) {
    let change = ChainChange::Applied { proposal_id: 8, surface: Surface::Memory, payload: json!({}) };
    wire(st, "c", 1, WorkspaceEvent::Committed(b.seal(5_000, change, &["b", "c"])));
    let head = st.chain.head.as_ref().expect("head").height;
    wire(st, "c", 2, WorkspaceEvent::chain_request(head + 1, st.known_heads()));
    assert_eq!(st.furthest_peer_ahead(), None);
    assert_eq!(st.head_lag().blocker(), Some(("c".into(), 5_000)));
}

#[test]
fn a_signed_gap_survives_an_intermediate_block() {
    let mut b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    signed_gap(&mut st, &b);
    b.commit_applied(7, &["b", "c"]);
    wire(&mut st, "b", 1, WorkspaceEvent::Committed(b.blocks[1].clone()));
    assert_eq!(st.chain.blocks, b.blocks);
    card(&mut st, 9);
    st.cmd_approve(ProposalId(9), None).expect_err("the signed gap still holds");
    let mut caught_up = st.chain.head.clone().expect("head");
    caught_up.height = 5_000;
    st.set_verified_head(caught_up);
    assert!(st.head_lag().blocker().is_none());
}

#[test]
fn a_signed_gap_survives_a_tip_swap() {
    let mut b = Builder::new(&SEATS, 2);
    let mut rival = b.clone();
    b.commit_applied(2, &["a", "b"]);
    rival.commit_applied(3, &["b", "c"]);
    if b.head_hash < rival.head_hash {
        std::mem::swap(&mut b, &mut rival);
    }
    let mut st = seat(&b, "a");
    signed_gap(&mut st, &b);
    wire(&mut st, "b", 1, WorkspaceEvent::Committed(rival.blocks[1].clone()));
    assert_eq!(st.chain.blocks, rival.blocks);
    assert_eq!(st.head_lag().blocker(), Some(("c".into(), 5_000)));
}

fn hold_cut(st: &mut State) {
    let (_, cut) = st.own_cut_state(0, st.cut_kind(false)).expect("local projection");
    wire(st, "c", 1, report(1));
    wire(st, "b", 1, WorkspaceEvent::CheckpointProposed {
        id: ProposalId(7), upto: 0, state_hash: cut.hash, folded: false,
    });
    assert!(st.chain.proposal_changes.contains_key(&7));
    assert!(!st.own_signature_stands(7));
}

#[tokio::test]
async fn a_held_cut_resumes_from_the_snapshot_without_another_proposal() {
    let b = Builder::new(&SEATS, 2);
    let (mut st, tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    assert!(st.persist_chain_now());
    hold_cut(&mut st);
    let original = st.proposal_change(7).expect("held cut");
    st.close_active_storage();
    let (ws, loaded) = molt_storage::open_workspace(&dir).expect("workspace");
    let snapshot = loaded.snapshot.expect("closing snapshot");
    assert_eq!(snapshot.state.held_memberships, [(7, original.clone())]);
    let mut moved = b.clone();
    moved.commit_applied(8, &["b", "c"]);
    let mut stale = seat(&moved, "a");
    stale.restore_dump(snapshot.state);
    stale.drain_held_seals();
    assert!(!stale.own_signature_stands(7) && stale.proposal_change(7).is_none());
    let mut ts = ws.read_transport_state();
    ts.identity_sk = Some(b.key("a").to_bytes().to_vec());
    ws.write_transport_state(&ts).expect("seat key");
    drop(ws);
    let mut back = super::unsaved_tests::reopen(tmp.path(), &dir);
    assert!(back.own_signature_stands(7), "resumed on open");
    back.drain_held_seals();
    assert_eq!(back.chain.lock.outbox.iter().filter(|e| matches!(e.body,
        WorkspaceEvent::Approved { id: ProposalId(7), .. })).count(), 1);
    assert_eq!(back.proposal_change(7), Some(original));
    assert!(!back.approves(7), "a cut is no standing vote");
    back.close_active_storage();
}

#[test]
fn a_locked_cut_after_a_disk_wait_still_announces_only_an_intent() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    st.chain.lock.enabled_override = Some(true);
    st.lock_force(true);
    assert_eq!(st.lock_mode(1), LockMode::Lock);
    st.chain.unsaved = true;
    hold_cut(&mut st);
    st.chain.unsaved = false;
    st.resume_after_chain_write();
    assert!(st.chain.lock.intent_sent.contains(&7), "the higher report cannot hold a lock intent");
    assert!(!st.chain.pending_sigs.contains_key(&7));
}

#[test]
fn a_passing_divergence_does_not_consume_a_held_cut() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    st.replica.as_mut().expect("seat").founded_ts = 999;
    hold_cut(&mut st);
    st.chain.diverged.insert("b".into(), molt_core::ChainDivergence {
        peer: "b".into(), since_height: 0, seen_ts: 1_000,
    });
    let known = st.known_heads();
    wire(&mut st, "c", 2, WorkspaceEvent::chain_request(1, known));
    assert!(st.head_lag().blocker().is_none() && st.chain_unsettled());
    st.drain_held_seals();
    assert!(!st.own_signature_stands(7));
    st.clear_divergence("b");
    assert!(!st.chain_unsettled());
    st.drain_held_seals();
    assert!(st.own_signature_stands(7), "resumed after the heal");
}

#[tokio::test(start_paused = true)]
async fn grace_elapses_even_if_the_wall_clock_goes_back() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(1));
    let first = ask(&mut st);
    level(&mut st, "b", 1, first);
    st.presence.clock_override = Some(900);
    tokio::time::advance(Duration::from_secs(20)).await;
    assert!(!st.chain_behind());
}

#[tokio::test(start_paused = true)]
async fn refresh_is_due_even_if_the_wall_clock_goes_back() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(1));
    let first = ask(&mut st);
    st.presence.clock_override = Some(900);
    tokio::time::advance(Duration::from_secs(30)).await;
    assert_ne!(ask(&mut st), first);
}

#[tokio::test(start_paused = true)]
async fn a_clock_correction_cannot_keep_an_answer_fresh() {
    let b = Builder::new(&SEATS, 2);
    let mut st = seat(&b, "a");
    wire(&mut st, "c", 1, report(1));
    ask(&mut st);
    at(&mut st, 30).await;
    let refresh = ask(&mut st);
    level(&mut st, "b", 1, refresh);
    at(&mut st, 89).await;
    assert!(!st.chain_behind());
    st.presence.clock_override = Some(1_021);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(st.chain_behind(), "60 seconds since the refresh");
}
