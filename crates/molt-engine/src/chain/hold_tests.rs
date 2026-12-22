// SPDX-License-Identifier: GPL-3.0-or-later

//! The final hold: when it is on, and what it keeps.

use super::membership_tests::heard;
use super::rank_tests::{card_beside, id_of, next_cut, note, pruned_and_extended, ranked, recover_request, seat, tip, SEATS};
use super::test_support::*;
use super::*;
use molt_core::chain::{BLOCK_V2_CAP, BLOCK_V2_FEATURE, FINAL_HOLD_CAP, FINAL_HOLD_FEATURE, RANK_CAP, RANK_FEATURE};
use molt_core::{ProposalId, Surface, WorkspaceEvent};
use serde_json::json;

/// 2-of-3 with `block-v2`, one card, then the vote for the hold at 2.
fn voted() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    b.commit_org(2, "set_features", FINAL_HOLD_FEATURE, &["a", "b"]);
    b
}

/// [`ranked`], founded with the hold too: a cut at 2, a card at 3.
pub(super) fn ranked_hold() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    b.push(cut);
    b.commit_applied(3, &["a", "b"]);
    b
}

/// `from` shows it holds `b`'s tip.
pub(super) fn shows(st: &mut crate::State, from: &str, seq: u64, b: &Builder) {
    wire(st, from, seq, WorkspaceEvent::Committed(b.blocks.last().expect("tip").clone()));
}

/// The enabling card is neither put up nor signed while one seat has not
/// announced the capability.
#[test]
fn the_hold_vote_waits_for_every_seat() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let older = vec![BLOCK_V2_CAP.to_string(), RANK_CAP.to_string()];
    let newer = [older.clone(), vec![FINAL_HOLD_CAP.to_string()]].concat();
    let announce = |st: &mut crate::State, seat: &str, caps: &[String]| {
        st.active.as_mut().expect("active").prefs.seat_caps.insert(seat.to_string(), caps.to_vec());
    };
    announce(&mut a, "b", &newer);
    let value = [a.effective_features(), vec![FINAL_HOLD_FEATURE.to_string()]].concat().join(" ");
    let payload = json!({ "op": "set_features", "value": value });
    assert_eq!(a.hold_not_ready().as_deref(), Some("c has not announced"));
    announce(&mut a, "c", &older);
    assert_eq!(a.hold_not_ready().as_deref(), Some("c runs an older build"));
    assert!(a.cmd_propose(Surface::Organization, payload.clone()).is_err(), "not put up");
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(41), surface: Surface::Organization, payload: payload.clone() });
    assert_eq!(a.sign_blocker(41).as_deref(), Some("c runs an older build"), "not signed");
    announce(&mut a, "c", &newer);
    assert_eq!(a.sign_blocker(41), None, "every seat can follow");
    a.cmd_propose(Surface::Organization, payload).expect("put up");
}

/// The vote switches the hold on only once every seat showed its block; a
/// founding with the key and a cut state that names it hold at once.
#[test]
fn the_hold_starts_once_its_block_is_final() {
    let b = voted();
    let mut a = seat("a", &b);
    assert_eq!((a.hold_from(), a.hold_on()), (Some(2), false));
    shows(&mut a, "b", 10, &b);
    assert!(!a.hold_on(), "c has not shown the block");
    shows(&mut a, "c", 10, &b);
    assert!(a.hold_on(), "every seat showed it");

    let founded = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, FINAL_HOLD_FEATURE], false);
    let a = seat("a", &founded);
    assert_eq!((a.hold_from(), a.hold_on()), (Some(0), true));

    let cut = next_cut(&b);
    let (a, _) = pruned_and_extended("a", &b, &cut);
    assert_eq!((a.hold_from(), a.hold_on()), (Some(cut.height), true));

    let a = seat("a", &ranked());
    assert_eq!((a.hold_from(), a.hold_on()), (None, false));
}

/// A device that would leave a final block does not rejoin a chain that
/// enabled the key, active or not.
#[test]
fn a_restore_without_the_hold_capability_is_refused() {
    let b = voted();
    let mut a = seat("a", &b);
    a.recovery.tickets.insert("t".to_string(), "c".to_string());
    let mut caps = vec![BLOCK_V2_CAP.to_string(), RANK_CAP.to_string()];
    recover_request(&mut a, &b, caps.clone());
    assert_eq!(a.session.notice, "recover-refused:c:c's device runs an older build");
    a.session.notice.clear();
    caps.push(FINAL_HOLD_CAP.to_string());
    recover_request(&mut a, &b, caps);
    assert!(!a.session.notice.starts_with("recover-refused"), "{}", a.session.notice);
}

/// A report raises the reached `F` when it arrives, not when somebody
/// reads it: the reporter's next frame may mark it diverged, and a
/// diverged seat shows nothing.
#[test]
fn a_report_alone_records_the_reached_f() {
    let mut b = ranked_hold();
    let first = b.seal(4, note(700), &["a", "b"]);
    let rival = card_beside(&b, &first, true, &["b", "c"]);
    let mut bs = seat("b", &b);
    b.push(first.clone());
    b.commit(note(701), &["a", "b"]);
    for (i, block) in b.blocks[4..].iter().enumerate() {
        let seq = 10 + u64::try_from(i).expect("small");
        wire(&mut bs, "a", seq, WorkspaceEvent::Committed(block.clone()));
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(block.clone()));
    }
    let top = b.blocks.last().expect("tip");
    // read raw: a read of F would raise it
    let reached = |st: &crate::State| st.final_reached.borrow().clone();
    assert_eq!(reached(&bs), Some((top.height, id_of(&b, top))));
    wire(&mut bs, "c", 20, WorkspaceEvent::Committed(rival));
    assert!(bs.chain.diverged.contains_key("c"));
    assert_eq!(reached(&bs), Some((top.height, id_of(&b, top))), "still names the block");
}

/// Five more blocks on `b`, each shown to `st` by both other seats; the
/// next free wire seq.
pub(super) fn five_final(st: &mut crate::State, b: &mut Builder) -> u64 {
    let mut seq = 10;
    for id in 700..705u64 {
        let block = b.commit(note(id), &["a", "b"]);
        for from in ["a", "c"] {
            wire(st, from, seq, WorkspaceEvent::Committed(block.clone()));
            seq += 1;
        }
    }
    seq
}

/// `rival` replaced nothing on `st`: the tip and F stand, the refusal is
/// named, its sender marked, nothing of it kept or asked for.
pub(super) fn stands(st: &crate::State, b: &Builder, from: &str) {
    let top = b.blocks.last().expect("tip");
    assert_eq!(tip(st), (top.height, id_of(b, top)), "the tip stands");
    assert_eq!(st.final_height(), top.height, "F stands");
    assert_eq!(st.chain.blocks.len(), usize::try_from(top.height - st.chain.blocks[0].height + 1).expect("small"));
    assert_eq!(st.chain.refusals.back().map(|r| r.rule.as_str()), Some("final"));
    assert!(st.chain.diverged.contains_key(from), "marked");
    assert!(st.chain.fork_candidates.is_empty() && st.chain.pending_blocks.is_empty(), "nothing kept");
    assert_eq!(st.chain.catchup_from, None, "nothing asked for");
}

/// A cut that arrives below F replaces nothing, whether or not F was read
/// before it came.
#[test]
fn a_late_cut_replaces_no_final_block() {
    for read in [false, true] {
        let mut b = ranked_hold();
        let cut = next_cut(&b);
        let mut bs = seat("b", &b);
        let seq = five_final(&mut bs, &mut b);
        if read {
            assert_eq!(bs.final_height(), 8);
        }
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(cut));
        stands(&bs, &b, "c");
    }
}

/// Nor does a card of lower identity.
#[test]
fn a_lower_card_replaces_no_final_block() {
    for read in [false, true] {
        let mut b = ranked_hold();
        let first = b.seal(4, note(700), &["a", "b"]);
        let rival = card_beside(&b, &first, true, &["b", "c"]);
        let mut bs = seat("b", &b);
        let seq = five_final(&mut bs, &mut b);
        if read {
            assert_eq!(bs.final_height(), 8);
        }
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(rival));
        stands(&bs, &b, "c");
    }
}

/// F at the head itself: the tip swap is held too.
#[test]
fn a_final_tip_is_not_swapped() {
    let mut b = ranked_hold();
    let first = b.seal(4, note(700), &["a", "b"]);
    let rival = card_beside(&b, &first, true, &["b", "c"]);
    let mut bs = seat("b", &b);
    b.push(first.clone());
    wire(&mut bs, "a", 10, WorkspaceEvent::Committed(first.clone()));
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(first));
    wire(&mut bs, "c", 11, WorkspaceEvent::Committed(rival));
    stands(&bs, &b, "c");
}

/// Below `block-v2` a block has variants by who attested it: once the
/// hold is on, the held one stays.
#[test]
fn an_attestation_variant_replaces_no_final_block() {
    let mut b = super::block_identity_tests::enabled(5);
    b.commit_org(90, "set_features", FINAL_HOLD_FEATURE, &["petra", "walter"]);
    let mut st = chain_peer_3("walter", &b);
    shows(&mut st, "petra", 10, &b);
    shows(&mut st, "dora", 10, &b);
    assert!(st.hold_on());
    let honest = b.blocks[1].clone();
    let variant = (0u32..64)
        .map(|i| {
            let mut v = honest.clone();
            v.sigs.push(molt_core::RosterAttestation { member: "zz".into(), sig: format!("{i:064x}") });
            v
        })
        .find(|v| st.block_id_of(v) < st.block_id_of(&honest))
        .expect("a lower variant");
    wire(&mut st, "dora", 11, WorkspaceEvent::Committed(variant));
    stands(&st, &b, "dora");
    assert_eq!(st.chain.blocks[1], honest);
}

/// A branch from 4 on, 50 blocks long, that loses only to the hold.
fn long_rival(b: &Builder) -> Vec<ChainBlock> {
    let first = b.seal(4, note(700), &["a", "b"]);
    let mut other = b.clone();
    other.push(card_beside(b, &first, true, &["b", "c"]));
    for id in 1000..1049u64 {
        other.commit(note(id), &["b", "c"]);
    }
    other.blocks[4..].to_vec()
}

/// A refused branch is known by its ids: however often and in whatever
/// order it is served, nothing of it is kept, asked for or refused anew.
#[test]
fn a_refused_branch_is_not_asked_for_again() {
    let mut b = ranked_hold();
    let rival = long_rival(&b);
    assert_eq!(rival.len(), 50);
    let mut bs = seat("b", &b);
    let mut seq = five_final(&mut bs, &mut b);
    heard(&mut bs, "c", 9_990, 10_000);
    let (asked, own) = (bs.chain.requests_sent, bs.next_seq);
    for _ in 0..3 {
        for block in &rival {
            wire(&mut bs, "c", seq, WorkspaceEvent::Committed(block.clone()));
            seq += 1;
        }
    }
    stands(&bs, &b, "c");
    assert_eq!(bs.chain.refusals.iter().filter(|r| r.rule == "final").count(), 1, "refused once");
    // a second seat on it is marked and told once, too
    for block in &rival {
        wire(&mut bs, "a", seq, WorkspaceEvent::Committed(block.clone()));
        seq += 1;
    }
    assert!(bs.chain.diverged.contains_key("a"));
    assert_eq!(bs.chain.requests_sent, asked, "nothing asked");
    assert_eq!(bs.next_seq, own + 2, "one head statement for each seat");
    // no retry: what parted at or below F comes back only by itself
    assert!(bs.chain_unsettled(), "c is heard on another branch");
    bs.chain.beacon_at = u64::MAX;
    for i in 1..20u64 {
        heard(&mut bs, "c", 10_000 + i * 60, 10_000 + i * 60);
        bs.chain_heal_tick();
    }
    assert_eq!(bs.chain.requests_sent, asked, "no retry");
}

/// A branch from below the `block-v2` activation names its blocks by the
/// other identity; it is known as one branch all the same.
#[test]
fn a_refused_branch_of_the_other_layout_is_known_too() {
    let mut b = super::block_identity_tests::enabled(5);
    b.commit_org(90, "set_features", FINAL_HOLD_FEATURE, &["petra", "walter"]);
    let other = super::block_identity_tests::plain(20);
    assert_eq!(other.republic_id, b.republic_id);
    for top_down in [false, true] {
        let mut st = chain_peer_3("walter", &b);
        shows(&mut st, "petra", 10, &b);
        shows(&mut st, "dora", 10, &b);
        assert!(st.hold_on());
        let mut rival = other.blocks[1..].to_vec();
        if top_down {
            rival.reverse();
        }
        for (i, block) in rival.into_iter().enumerate() {
            wire(&mut st, "dora", 11 + u64::try_from(i).expect("small"), WorkspaceEvent::Committed(block));
        }
        stands(&st, &b, "dora");
    }
}

/// The same branch from its top down: the parts wait until its lowest
/// block names it, then all go.
#[test]
fn a_refused_branch_is_dropped_in_any_order() {
    let mut b = ranked_hold();
    let rival = long_rival(&b);
    let mut bs = seat("b", &b);
    let first = five_final(&mut bs, &mut b);
    for (seq, block) in (first..).zip(rival.iter().rev()) {
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(block.clone()));
    }
    stands(&bs, &b, "c");
}

/// F can pass a height while a run at it is already stashed: the run is
/// judged by F at the decision, not at its arrival.
#[test]
fn a_stashed_run_is_judged_by_the_final_height_of_now() {
    let mut b = ranked_hold();
    let rival = long_rival(&b);
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    bs.chain.fork_candidates.insert(4, rival[0].clone());
    let foreign = b.seal_on(9, &"ab".repeat(32), note(999), &["b", "c"]);
    wire(&mut bs, "c", seq, WorkspaceEvent::Committed(foreign));
    assert!(!bs.chain.fork_candidates.contains_key(&4));
    assert_eq!((tip(&bs).0, bs.final_height()), (8, 8), "the tip stands");
    assert_eq!(bs.chain.refusals.back().map(|r| r.rule.as_str()), Some("final"));
}

/// Evidence taken from another seat by hand is held to the same rule.
#[test]
fn adopted_evidence_replaces_no_final_block() {
    let mut b = ranked_hold();
    let rival = long_rival(&b);
    let mut bs = seat("b", &b);
    five_final(&mut bs, &mut b);
    for _ in 0..2 {
        assert_eq!(bs.adopt_branch("c", rival.clone()), ("dropped:final".to_string(), 4));
        stands(&bs, &b, "c");
    }
}

/// Above F the rule at one height decides as ever.
#[test]
fn a_rival_above_f_still_wins() {
    let mut b = ranked_hold();
    let first = b.seal(4, note(700), &["a", "b"]);
    let rival = card_beside(&b, &first, true, &["b", "c"]);
    let mut bs = seat("b", &b);
    shows(&mut bs, "a", 10, &b);
    shows(&mut bs, "c", 10, &b);
    b.push(first.clone());
    wire(&mut bs, "a", 11, WorkspaceEvent::Committed(first));
    b.commit(note(701), &["a", "b"]);
    shows(&mut bs, "a", 12, &b);
    assert_eq!((tip(&bs).0, bs.final_height(), bs.hold_on()), (5, 3, true));
    wire(&mut bs, "c", 11, WorkspaceEvent::Committed(rival.clone()));
    assert_eq!(tip(&bs), (4, id_of(&b, &rival)), "re-based onto it");
    assert_eq!(bs.final_height(), 3);
}

/// Without the key, or before its block is final, the old rule stands.
#[test]
fn without_the_key_the_old_rule_stands() {
    let mut b = ranked();
    let cut = next_cut(&b);
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    assert_eq!(bs.final_height(), 8);
    wire(&mut bs, "c", seq, WorkspaceEvent::Committed(cut.clone()));
    assert_eq!(tip(&bs), (cut.height, id_of(&b, &cut)));

    let mut b = voted();
    let other = b.clone();
    let mut bs = seat("b", &b);
    let first = b.commit(note(700), &["a", "b"]);
    wire(&mut bs, "a", 10, WorkspaceEvent::Committed(first.clone()));
    let rival = card_beside(&other, &first, true, &["b", "c"]);
    assert!(!bs.hold_on(), "c has not shown the enabling block");
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(rival.clone()));
    assert_eq!(tip(&bs), (rival.height, id_of(&b, &rival)));
}

/// A reopened seat holds what it reached before any report comes in.
#[test]
fn a_reopen_keeps_the_hold() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = voted();
    let first = b.seal(3, note(700), &["a", "b"]);
    let rival = card_beside(&b, &first, true, &["b", "c"]);
    b.push(first);
    let (mut bs, _tmp, dir) = crate::tests::stored_chain_signer(&b, "b", &SEATS);
    shows(&mut bs, "a", 10, &b);
    shows(&mut bs, "c", 10, &b);
    assert!(bs.hold_on());
    let mut back = crate::tests::reopen_chain_signer(bs, &dir, &b, "b", true);
    assert!(back.chain.peer_on_branch.is_empty(), "no report yet");
    assert!(back.hold_on());
    wire(&mut back, "c", 11, WorkspaceEvent::Committed(rival));
    stands(&back, &b, "c");
}

/// Under the key a cut counts only with every seat's signature. A holder
/// of the whole chain and one anchored at a cut reach the same verdict.
#[test]
fn a_cut_below_all_signatures_is_refused_under_the_hold() {
    // (key voted, the cut's signers) -> accepted
    let cases: [(bool, &[&str], bool); 4] =
        [(true, &["a", "b"], false), (true, &SEATS, true), (false, &["a", "b"], true), (false, &SEATS, true)];
    for (key, signers, accepted) in cases {
        let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        b.commit_applied(1, &["a", "b"]);
        if key {
            b.commit_org(2, "set_features", FINAL_HOLD_FEATURE, &["a", "b"]);
        }
        let anchored = |b: &Builder, from: u64| {
            let blob = checkpoint_state(&b.blocks, from - 1).expect("state");
            let suffix: Vec<ChainBlock> = b.blocks.iter().filter(|x| x.height >= from).cloned().collect();
            walk_suffix_chain(&blob, &suffix, &b.republic_id, Held::wiki(None)).map(|_| ())
        };
        // the cut itself as an anchor
        let full = next_cut(&b);
        let mut first = b.clone();
        first.push(b.seal(full.height, full.change.clone(), signers));
        assert_eq!(verify_chain(&first.blocks).is_ok(), accepted, "{key} {signers:?}: whole chain");
        assert_eq!(anchored(&first, full.height).is_ok(), accepted, "{key} {signers:?}: the anchor");
        // a later cut, seen from an earlier one
        let mut later = b.clone();
        later.push(full.clone());
        later.commit_applied(9, &["a", "b"]);
        let cut = next_cut(&later);
        let short = later.seal(cut.height, cut.change.clone(), signers);
        later.push(short);
        assert_eq!(verify_chain(&later.blocks).is_ok(), accepted, "{key} {signers:?}: whole chain, later");
        assert_eq!(anchored(&later, full.height).is_ok(), accepted, "{key} {signers:?}: above an anchor");
        if !accepted {
            let mut a = seat("a", &b);
            wire(&mut a, "b", 10, WorkspaceEvent::Committed(first.blocks.last().expect("cut").clone()));
            assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(full.height - 1), "not applied");
            assert!(a.chain.checkpoint_blob.is_none(), "nothing pruned");
            assert_eq!(a.chain.refusals.back().map(|r| r.rule.as_str()), Some("threshold"));
        }
    }
}

/// A cut of m signatures below the enabling block stays valid: the rule
/// starts above that block.
#[test]
fn a_cut_below_the_enabling_block_keeps_the_threshold() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    let short = b.seal(cut.height, cut.change.clone(), &["a", "b"]);
    b.push(short);
    b.commit_org(2, "set_features", FINAL_HOLD_FEATURE, &["a", "b"]);
    verify_chain(&b.blocks).expect("the whole chain");
    let blob = checkpoint_state(&b.blocks, cut.height - 1).expect("state");
    walk_suffix_chain(&blob, &b.blocks[2..], &b.republic_id, Held::wiki(None)).expect("from the cut");
}

/// `other` grown to `upto` by b and c, its cut state there and the cut.
fn served_cut(other: &mut Builder, upto: u64) -> (molt_core::CheckpointState, ChainBlock) {
    let mut id = 1000;
    while other.blocks.last().expect("tip").height < upto {
        other.commit(note(id), &["b", "c"]);
        id += 1;
    }
    (checkpoint_state(&other.blocks, upto).expect("state"), next_cut(other))
}

/// A cut state stands in for the blocks below it, so under the hold it has
/// to carry every decision final here, each as it was made.
#[test]
fn a_served_cut_without_a_final_decision_is_refused() {
    let mut b = ranked_hold();
    let base = b.clone();
    let mut bs = seat("b", &b);
    let mut seq = five_final(&mut bs, &mut b);
    // one lacks the final cards, one names another payload for a final id
    let mut lacking = base.clone();
    let mut altered = base;
    for id in 700..705u64 {
        let payload = json!({ "op": "add_note", "id": id, "other": id == 702 });
        altered.commit(ChainChange::Applied { proposal_id: id, surface: Surface::Memory, payload }, &["b", "c"]);
    }
    for other in [&mut lacking, &mut altered] {
        let (blob, cut) = served_cut(other, 12);
        for body in [WorkspaceEvent::CheckpointServed { blob }, WorkspaceEvent::Committed(cut)] {
            wire(&mut bs, "c", seq, body);
            seq += 1;
        }
        stands(&bs, &b, "c");
        assert!(bs.chain.served_blobs.is_empty(), "the stash is free again");
    }
}

/// The honest cut of this branch still brings a seat forward.
#[test]
fn a_served_cut_with_every_final_decision_is_taken() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    let (blob, cut) = served_cut(&mut b, 12);
    wire(&mut bs, "c", seq, WorkspaceEvent::CheckpointServed { blob });
    wire(&mut bs, "c", seq + 1, WorkspaceEvent::Committed(cut.clone()));
    assert_eq!(tip(&bs), (cut.height, id_of(&b, &cut)));
    assert_eq!((bs.final_height(), bs.hold_on()), (cut.height, true));
}

/// Status names the kept block until the seat is back.
#[test]
fn status_names_the_kept_block_until_the_seat_is_back() {
    let mut b = ranked_hold();
    let rival = long_rival(&b);
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    let sync = bs.chain_sync();
    assert_eq!((sync.hold_since, sync.final_kept), (1, None));
    bs.presence.clock_override = Some(77);
    wire(&mut bs, "c", seq, WorkspaceEvent::Committed(rival[0].clone()));
    let hash = id_of(&b, &b.blocks[4])[..12].to_string();
    let kept = molt_core::FinalKept { peer: "c".to_string(), height: 4, hash, at: 77 };
    assert_eq!(bs.chain_sync().final_kept, Some(kept.clone()));
    assert_eq!(bs.session.notice, "final-kept:c:4");
    bs.session.notice.clear();
    bs.presence.clock_override = Some(99);
    wire(&mut bs, "c", seq + 1, WorkspaceEvent::Committed(rival[1].clone()));
    assert_eq!((bs.chain_sync().final_kept, bs.session.notice.as_str()), (Some(kept), ""), "said once");
    shows(&mut bs, "c", seq + 2, &b);
    assert_eq!(bs.chain_sync().final_kept, None, "c is back");
    assert_eq!(seat("a", &ranked()).chain_sync().hold_since, 0, "off without the key");
}

/// A cut that lacks a signature the hold asks for is refused before it
/// takes the tip.
#[test]
fn a_cut_below_all_signatures_never_takes_the_tip() {
    let mut b = ranked_hold();
    let ChainBlock { height, change, .. } = next_cut(&b);
    let cut = b.seal(height, change, &["a", "c"]);
    let card = card_beside(&b, &cut, false, &["a", "b"]);
    b.push(card);
    let mut bs = seat("b", &b);
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(cut));
    let top = b.blocks.last().expect("tip");
    assert_eq!(tip(&bs), (top.height, id_of(&b, top)));
    assert_eq!(bs.chain.refusals.back().map(|r| r.rule.as_str()), Some("threshold"));
    assert_eq!(bs.chain.fork_decisions, 0, "nothing was swapped");
}

/// A cut state with every final decision that does not enable the hold is
/// not this branch's.
#[test]
fn a_served_cut_without_the_hold_is_refused() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    let mut other = ranked();
    assert_eq!(other.republic_id, b.republic_id);
    for id in 700..705u64 {
        other.commit(note(id), &["b", "c"]);
    }
    let (blob, cut) = served_cut(&mut other, 12);
    wire(&mut bs, "c", seq, WorkspaceEvent::CheckpointServed { blob });
    wire(&mut bs, "c", seq + 1, WorkspaceEvent::Committed(cut));
    stands(&bs, &b, "c");
    assert!(bs.chain.served_blobs.is_empty());
}

/// Below `block-v2` one decision has any number of ids: they draw one head
/// statement, not one each.
#[test]
fn variants_of_one_block_draw_one_head_statement() {
    let mut b = super::block_identity_tests::enabled(5);
    b.commit_org(90, "set_features", FINAL_HOLD_FEATURE, &["petra", "walter"]);
    let mut st = chain_peer_3("walter", &b);
    shows(&mut st, "petra", 10, &b);
    shows(&mut st, "dora", 10, &b);
    let own = st.next_seq;
    for i in 0..10u64 {
        let mut variant = b.blocks[1].clone();
        variant.sigs.push(molt_core::RosterAttestation { member: "zz".into(), sig: format!("{i:064x}") });
        wire(&mut st, "dora", 11 + 2 * i, WorkspaceEvent::Committed(variant));
        assert!(st.chain.diverged.contains_key("dora"));
        shows(&mut st, "dora", 12 + 2 * i, &b);
        assert!(!st.chain.diverged.contains_key("dora"));
    }
    assert_eq!(st.next_seq, own + 1);
}

/// What `st` left in `transport.state`, closed without another save.
fn on_disk(st: crate::State, dir: &std::path::Path) -> molt_core::TransportState {
    let snap = st.snapshot_now();
    st.active.as_ref().expect("stored").handle.clone().close(Some(snap));
    drop(st);
    molt_storage::open_workspace(dir).expect("open").0.read_transport_state()
}

/// The reached F never names a block that is not on disk.
#[test]
fn the_reached_f_is_saved_after_its_block() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let seats = ["a", "b"];
    for recovers in [false, true] {
        let mut b = Builder::new_with_features(&seats, 2, &[BLOCK_V2_FEATURE, FINAL_HOLD_FEATURE], false);
        let (mut bs, _tmp, dir) = crate::tests::stored_chain_signer(&b, "b", &seats);
        bs.chain.lock.fail_chain_writes = true;
        b.commit(note(700), &seats);
        shows(&mut bs, "a", 10, &b);
        assert_eq!(bs.final_height(), 1, "extends and reports in one frame");
        bs.cmd_net_delivery_tick().expect("tick");
        if recovers {
            bs.chain.lock.fail_chain_writes = false;
            assert!(bs.persist_chain_now());
            bs.cmd_net_delivery_tick().expect("tick");
        }
        assert_eq!(on_disk(bs, &dir).final_reached, u64::from(recovers));
    }
}

/// A save the writer had no room for goes out on a later beat.
#[test]
fn a_refused_save_is_made_later() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = voted();
    let (mut bs, _tmp, dir) = crate::tests::stored_chain_signer(&b, "b", &SEATS);
    bs.drop_seam.refuse_saves.store(true, SeqCst);
    bs.set_link_coordinator("ab".repeat(32));
    shows(&mut bs, "a", 10, &b);
    shows(&mut bs, "c", 10, &b);
    assert_eq!(bs.final_height(), 2);
    bs.drop_seam.refuse_saves.store(false, SeqCst);
    bs.cmd_net_delivery_tick().expect("tick");
    let ts = on_disk(bs, &dir);
    assert_eq!((ts.final_reached, ts.link_coordinator), (2, "ab".repeat(32)));
}

/// Another attestation of a block held here is that block, also once F
/// reached it while the other one still waits beside the chain.
#[test]
fn the_own_block_attested_otherwise_is_no_rival() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    let mut seq = five_final(&mut bs, &mut b);
    let mut run: Vec<ChainBlock> = (800..803).map(|id| b.commit(note(id), &["a", "c"])).collect();
    let mut fuller = b.clone();
    fuller.head_hash = id_of(&b, &run[0]);
    let fuller = fuller.seal(run[1].height, run[1].change.clone(), &SEATS);
    let next = b.commit(note(803), &["a", "c"]);
    run.insert(1, fuller.clone());
    // the gap below them closes last
    run.rotate_left(1);
    for block in &run {
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(block.clone()));
        seq += 1;
    }
    assert!(bs.chain.fork_spares.is_empty(), "applied: nothing of it waits");
    for from in ["a", "c"] {
        wire(&mut bs, from, seq, WorkspaceEvent::Committed(run[2].clone()));
        seq += 1;
    }
    assert_eq!(bs.final_height(), run[2].height);
    assert!(bs.chain.refusals.is_empty());
    wire(&mut bs, "c", seq, WorkspaceEvent::Committed(next.clone()));
    assert_eq!(tip(&bs), (next.height, id_of(&b, &next)));
}

/// Nor is it one when it is left beside the chain, or refused outright.
#[test]
fn the_own_block_left_beside_the_chain_is_no_fork() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    let own = &b.blocks[6];
    let mut fuller = own.clone();
    fuller.sigs.push(molt_core::RosterAttestation { member: "zz".into(), sig: "00".into() });
    bs.chain.fork_spares.push(fuller);
    assert!(bs.passed_forks().is_empty());
    shows(&mut bs, "c", seq, &b);
    assert!(bs.chain.refusals.is_empty());
}

#[test]
fn the_id_of_a_held_block_is_never_refused() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    let seq = five_final(&mut bs, &mut b);
    bs.remember_refused(&[b.blocks[6].clone()]);
    assert!(!bs.chain.final_refused.contains(&id_of(&b, &b.blocks[6])));
    let next = b.commit(note(803), &["a", "c"]);
    for (from, seq) in [("a", seq), ("c", seq + 1)] {
        wire(&mut bs, from, seq, WorkspaceEvent::Committed(next.clone()));
    }
    assert_eq!(tip(&bs).0, next.height);
}

/// A refused block leaves with every attestation of it held here, however
/// often it is refused.
#[test]
fn a_refused_block_leaves_no_twin() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    let below = b.clone();
    let seq = five_final(&mut bs, &mut b);
    let rival = below.seal(below.blocks.last().expect("tip").height + 1, note(900), &["b", "c"]);
    let mut twin = rival.clone();
    twin.sigs.reverse();
    for n in 0..2 {
        wire(&mut bs, "c", seq + n, WorkspaceEvent::Committed(rival.clone()));
        bs.chain.fork_spares.push(twin.clone());
        bs.chain.fork_candidates.insert(twin.height, twin.clone());
    }
    wire(&mut bs, "c", seq + 2, WorkspaceEvent::Committed(rival));
    assert!(bs.chain.fork_spares.is_empty() && bs.chain.fork_candidates.is_empty());
}

/// F is read once for a frame, not once for each stashed block.
#[test]
fn the_final_height_is_read_once_for_all_stashed_blocks() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    five_final(&mut bs, &mut b);
    let block = b.blocks.last().expect("tip").clone();
    for n in 0..200 {
        let far = ChainBlock { height: block.height + 2 + n, ..block.clone() };
        bs.chain.fork_candidates.insert(far.height, far.clone());
        bs.chain.fork_spares.push(far);
    }
    bs.chain.stash_work.set(Some(40));
    assert!(!bs.judge_stashed_run());
}

/// What waits beside one republic's chain is gone when another is opened.
#[test]
fn a_switch_leaves_nothing_of_the_hold() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    five_final(&mut bs, &mut b);
    let block = b.blocks.last().expect("tip").clone();
    bs.chain.fork_candidates.insert(block.height, block.clone());
    bs.chain.fork_spares.push(block);
    bs.reset_workspace_state();
    assert!(bs.chain.fork_candidates.is_empty() && bs.chain.fork_spares.is_empty());
    assert!(bs.final_reached.borrow().is_none());
}
