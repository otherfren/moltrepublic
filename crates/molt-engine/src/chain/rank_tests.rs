// SPDX-License-Identifier: GPL-3.0-or-later

//! The rank at one height (`docs_archive/rejoin/rejoin_completion_plan.md` §C.4c,
//! `docs_archive/chain/merge_chain_design.md` §4.4): a cut with n signatures,
//! then a `Restored`, then any other block, then the lower identity; from
//! the height after the enabling block.

use super::test_support::*;
use super::*;
use molt_core::chain::{BLOCK_V2_FEATURE, RANK_FEATURE};
use molt_core::{ChainChange, MembershipOp, ProposalId, ProposalState, Surface, WorkspaceEvent};
use serde_json::json;

pub(super) const SEATS: [&str; 3] = ["a", "b", "c"];

/// 2-of-3 on `a`, `b`, `c`, founded with the key (active from 1); a cut
/// at 2, one more card at 3.
pub(super) fn ranked() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    b.push(cut);
    b.commit_applied(3, &["a", "b"]);
    b
}

/// An n-of-n cut over everything `b` holds, at the next height.
pub(super) fn next_cut(b: &Builder) -> ChainBlock {
    let upto = b.blocks.last().expect("blocks").height;
    let state = checkpoint_state(&b.blocks, upto).expect("state");
    b.seal(upto + 1, ChainChange::Checkpoint { upto, state_hash: checkpoint_state_hash(&state) }, &SEATS)
}

pub(super) fn id_of(b: &Builder, block: &ChainBlock) -> String {
    block_id(&b.republic_id, block, b.v2_from)
}

pub(super) fn note(id: u64) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": id }) }
}

/// A card at the next height signed by `signers`, on the wanted side of
/// `than` (`lower`: a smaller identity).
pub(super) fn card_beside(b: &Builder, than: &ChainBlock, lower: bool, signers: &[&str]) -> ChainBlock {
    let h = b.blocks.last().expect("blocks").height + 1;
    (0..64u64)
        .map(|i| b.seal(h, note(500 + i), signers))
        .find(|c| (id_of(b, c) < id_of(b, than)) == lower)
        .expect("a card on the wanted side")
}

/// `c`'s restore onto transport key `npk`, at the next height.
fn restore_of_c(b: &Builder, npk: &str) -> ChainBlock {
    let h = b.blocks.last().expect("blocks").height + 1;
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "c".to_string(),
        identity_pk: b.pk("c"),
        nostr_pk: Some(npk.to_string()),
        relays: Vec::new(),
        consent: None,
    };
    b.seal(h, change, &["a", "b"])
}

pub(super) fn tip(st: &crate::State) -> (u64, String) {
    st.chain.head.as_ref().map(|h| (h.height, h.hash.clone())).expect("head")
}

pub(super) fn seat(name: &str, b: &Builder) -> crate::State {
    genesis_seat(name, b, b.blocks.clone())
}

/// A card `c` proposed whose block `card` carries `seat`'s signature: the
/// deliberation lands first, then the sealed block.
fn deliberated(st: &mut crate::State, card: &ChainBlock, seq: u64) -> u64 {
    let ChainChange::Applied { proposal_id, surface, payload } = card.change.clone() else {
        panic!("a card");
    };
    wire(st, "c", seq, WorkspaceEvent::Proposed { id: ProposalId(proposal_id), surface, payload });
    wire(st, "c", seq + 1, WorkspaceEvent::Committed(card.clone()));
    assert_eq!(st.proposals[&proposal_id].state, ProposalState::Applied);
    proposal_id
}

/// The card lost its height on `st`: it is open again with `st`'s own
/// signature standing at the new head + 1, and `a`'s signature there
/// seals it above.
fn re_seals_above(st: &mut crate::State, b: &Builder, id: u64) {
    let above = st.chain.head.as_ref().expect("head").height + 1;
    assert_eq!(st.proposals[&id].state, ProposalState::Proposed, "back to the vote");
    let me = st.member();
    let pending = st.chain.pending_sigs.get(&id).expect("collects again");
    assert_eq!(pending.height, above);
    assert!(pending.sigs.iter().any(|s| s.member == me), "the own signature stands");
    let change = st.proposal_change(id).expect("change");
    let sig = molt_storage::identity_sign(b.key("a"), &st.signing_bytes_at(above, &change));
    st.receive_approval(id, "a", above, &sig);
    assert_eq!(st.chain.head.as_ref().expect("head").height, above, "re-sealed above");
    assert_eq!(st.proposals[&id].state, ProposalState::Applied);
}

/// A restore and a lower card at one height: the restore wins in every
/// arrival order, at the tip and below it, and the card re-seals above.
#[test]
fn a_restore_outranks_a_lower_card_in_every_order() {
    let b = ranked();
    let restore = restore_of_c(&b, &"dd".repeat(32));
    let card = card_beside(&b, &restore, true, &["b", "c"]);
    // a: the restore first
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(restore.clone()));
    wire(&mut a, "c", 11, WorkspaceEvent::Committed(card.clone()));
    // b: its own card first, then the restore at the tip
    let mut bs = seat("b", &b);
    let id = deliberated(&mut bs, &card, 10);
    wire(&mut bs, "a", 12, WorkspaceEvent::Committed(restore.clone()));
    // c: the card and one block above it, then the restore below the tip
    let mut cs = seat("c", &b);
    wire(&mut cs, "b", 10, WorkspaceEvent::Committed(card.clone()));
    let mut on_card = b.clone();
    on_card.push(card.clone());
    let above = on_card.commit(note(99), &["b", "c"]);
    wire(&mut cs, "b", 11, WorkspaceEvent::Committed(above));
    wire(&mut cs, "a", 12, WorkspaceEvent::Committed(restore.clone()));
    let want = (restore.height, id_of(&b, &restore));
    assert_eq!(tip(&a), want, "a keeps the restore");
    assert_eq!(tip(&bs), want, "b swaps onto it");
    assert_eq!(tip(&cs), want, "c re-bases onto it");
    re_seals_above(&mut bs, &b, id);
}

/// The ignored 5f twin with a deliberated card: the seat that sealed the
/// card takes the cut and the card re-seals above it.
#[test]
fn a_card_displaced_by_a_cut_re_seals_above_it() {
    let b = ranked();
    let cut = next_cut(&b);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let mut bs = seat("b", &b);
    let id = deliberated(&mut bs, &card, 10);
    wire(&mut bs, "a", 12, WorkspaceEvent::Committed(cut.clone()));
    assert_eq!(tip(&bs), (cut.height, id_of(&b, &cut)), "the cut holds the height");
    assert!(bs.chain.checkpoint_blob.is_some(), "pruned to it");
    re_seals_above(&mut bs, &b, id);
}

/// A cut outranks a restore at its height, whichever identity is lower.
#[test]
fn a_cut_outranks_a_restore() {
    let b = ranked();
    let cut = next_cut(&b);
    let restore = (0..64u8)
        .map(|i| restore_of_c(&b, &format!("{:02x}", i).repeat(32)))
        .find(|r| id_of(&b, r) < id_of(&b, &cut))
        .expect("a lower restore");
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(restore.clone()));
    wire(&mut a, "c", 11, WorkspaceEvent::Committed(cut.clone()));
    let mut bs = seat("b", &b);
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(cut.clone()));
    wire(&mut bs, "a", 11, WorkspaceEvent::Committed(restore));
    let want = (cut.height, id_of(&b, &cut));
    assert_eq!(tip(&a), want);
    assert_eq!(tip(&bs), want);
}

/// Two blocks of one class fall through to the lower identity: two
/// restores of one seat, and two cards.
#[test]
fn one_class_falls_through_to_the_lower_identity() {
    let b = ranked();
    let r1 = restore_of_c(&b, &"d1".repeat(32));
    let r2 = restore_of_c(&b, &"d2".repeat(32));
    let (low, high) = if id_of(&b, &r1) < id_of(&b, &r2) { (r1, r2) } else { (r2, r1) };
    let card = card_beside(&b, &low, false, &["b", "c"]);
    let lower_card = card_beside(&b, &card, true, &["a", "c"]);
    for (first, second, winner) in [(&low, &high, &low), (&high, &low, &low), (&card, &lower_card, &lower_card), (&lower_card, &card, &lower_card)] {
        let mut a = seat("a", &b);
        wire(&mut a, "b", 10, WorkspaceEvent::Committed(first.clone()));
        wire(&mut a, "c", 11, WorkspaceEvent::Committed(second.clone()));
        assert_eq!(tip(&a), (winner.height, id_of(&b, winner)));
    }
}

/// The key's set_features card at the next height, its identity on the
/// wanted side of `than`.
fn enabling_beside(b: &Builder, than: &ChainBlock, lower: bool) -> ChainBlock {
    let value = format!("{BLOCK_V2_FEATURE} {RANK_FEATURE}");
    let h = b.blocks.last().expect("blocks").height + 1;
    (0..64u64)
        .map(|i| {
            let payload = json!({ "op": "set_features", "value": value });
            b.seal(h, ChainChange::Applied { proposal_id: 900 + i, surface: Surface::Organization, payload }, &["a", "b"])
        })
        .find(|c| (id_of(b, c) < id_of(b, than)) == lower)
        .expect("an enabling card on the wanted side")
}

/// Below H nothing changes: at the enabling block's own height a restore
/// does not outrank the lower enabling card, on the seat holding the card.
#[test]
fn at_the_enabling_height_the_lower_identity_wins() {
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let restore = restore_of_c(&b, &"dd".repeat(32));
    let enabling = enabling_beside(&b, &restore, true);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(enabling.clone()));
    assert_eq!(a.chain_sync().rank_since, enabling.height + 1);
    wire(&mut a, "b", 11, WorkspaceEvent::Committed(restore));
    assert_eq!(tip(&a), (enabling.height, id_of(&b, &enabling)), "not ranked at the enabling height");
}

/// The key enabled by a vote at e: H = e + 1, with no cut in between.
#[test]
fn a_vote_activates_the_rank_at_the_next_height() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", &format!("{BLOCK_V2_FEATURE} {RANK_FEATURE}"), &["a", "b"]);
    let e = b.blocks.last().expect("blocks").height;
    assert_eq!(seat("a", &b).chain_sync().rank_since, e + 1);
    let restore = restore_of_c(&b, &"dd".repeat(32));
    let card = card_beside(&b, &restore, true, &["b", "c"]);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(restore.clone()));
    wire(&mut a, "c", 11, WorkspaceEvent::Committed(card.clone()));
    let mut bs = seat("b", &b);
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(card));
    wire(&mut bs, "a", 11, WorkspaceEvent::Committed(restore.clone()));
    let want = (restore.height, id_of(&b, &restore));
    assert_eq!(tip(&a), want, "active at e + 1");
    assert_eq!(tip(&bs), want, "active at e + 1");
}

/// A founding that ratifies the key ranks from height 1.
#[test]
fn a_founding_with_the_key_ranks_from_one() {
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    assert_eq!(seat("a", &b).chain_sync().rank_since, 1);
}

/// A chain without the key keeps today's rule above any number of cuts.
#[test]
fn a_chain_without_the_key_never_ranks() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    b.push(cut);
    b.commit_applied(3, &["a", "b"]);
    let restore = restore_of_c(&b, &"dd".repeat(32));
    let card = card_beside(&b, &restore, true, &["b", "c"]);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(restore));
    wire(&mut a, "c", 11, WorkspaceEvent::Committed(card.clone()));
    assert_eq!(tip(&a), (card.height, id_of(&b, &card)));
}

/// A seat that pruned to the cut and sealed above it keeps its anchor
/// when the lower card arrives, marks the sender until it re-bases, and
/// serves it our branch.
#[test]
fn a_seat_on_its_anchor_cut_keeps_it_and_serves_the_card_seat() {
    let b = ranked();
    let cut = next_cut(&b);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(cut.clone()));
    let mut on_cut = b.clone();
    on_cut.push(cut.clone());
    let above = on_cut.commit(note(77), &["a", "b"]);
    wire(&mut a, "b", 11, WorkspaceEvent::Committed(above.clone()));
    assert_eq!(a.chain.blocks.first().map(|x| x.height), Some(cut.height), "anchored on the cut");
    let sent = a.next_seq;
    wire(&mut a, "c", 12, WorkspaceEvent::Committed(card));
    assert_eq!(tip(&a), (above.height, id_of(&on_cut, &above)), "the anchor holds");
    assert!(a.chain.diverged.contains_key("c"), "marked until it re-bases");
    assert!(a.next_seq > sent, "our branch is served");
}

/// D3: adopted evidence never moves the anchor (R2). A run at the anchor
/// cut cannot link as evidence (the height below is pruned); handed to the
/// rule directly it is kept, the sender marked, the anchor unmoved.
#[test]
fn adopted_evidence_never_moves_the_anchor() {
    let b = ranked();
    let cut = next_cut(&b);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let (mut a, on_cut) = pruned_and_extended("a", &b, &cut);
    let held = tip(&a);
    assert_eq!(a.new_part(std::slice::from_ref(&card)), Err("does not link to this chain".to_string()));
    assert_eq!(a.adopt_branch("c", vec![card]), ("kept".to_string(), cut.height));
    assert_eq!(tip(&a), held, "the anchor holds");
    assert_eq!(a.chain.blocks.first().map(|x| id_of(&on_cut, x)), Some(id_of(&on_cut, &cut)), "anchored on the cut");
    assert!(a.chain.diverged.contains_key("c"), "marked until it re-bases");
}

/// A mixed group: while one seat has not announced the capability the
/// enabling card is neither put up nor signed.
#[test]
fn a_mixed_group_does_not_enable_the_rank() {
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let mut a = seat("a", &b);
    a.chain.rank_caps_override = Some(false);
    let payload = json!({ "op": "set_features", "value": RANK_FEATURE });
    assert!(a.cmd_propose(Surface::Organization, payload.clone()).is_err(), "not put up");
    // a card another seat put up is not signed here either
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(41), surface: Surface::Organization, payload: payload.clone() });
    assert!(a.sign_blocker(41).is_some(), "not signed");
    a.chain.rank_caps_override = Some(true);
    assert_eq!(a.sign_blocker(41), None, "every seat can follow");
    assert!(a.cmd_propose(Surface::Organization, payload).is_ok());
}

/// The other two gates: `block-v2` on, no cut open.
#[test]
fn the_enabling_card_waits_for_block_v2_and_an_open_cut() {
    let payload = json!({ "op": "set_features", "value": RANK_FEATURE });
    let old = Builder::new_with_features(&SEATS, 2, &[], false);
    let mut a = seat("a", &old);
    a.chain.rank_caps_override = Some(true);
    assert!(a.cmd_propose(Surface::Organization, payload.clone()).is_err(), "needs block-v2");
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let mut a = seat("a", &b);
    a.chain.rank_caps_override = Some(true);
    let Ok(molt_core::Reply::Proposed { .. }) = a.cmd_propose_checkpoint() else {
        panic!("a cut is open");
    };
    let payload = json!({ "op": "set_features", "value": RANK_FEATURE });
    assert!(a.cmd_propose(Surface::Organization, payload).is_err(), "waits for the open cut");
}

pub(super) fn recover_request(coord: &mut crate::State, b: &Builder, caps: Vec<String>) {
    let kp_hex = kp_hex_for(b, "c");
    let proof = crate::make_seat_proof(b.key("c"), "t", &kp_hex, &b.republic_id, "", &[]);
    coord
        .cmd_net_recover_requested(
            "c".to_string(),
            b.pk("c"),
            kp_hex,
            "t".to_string(),
            proof,
            String::new(),
            Vec::new(),
            String::new(),
            String::new(),
            String::new(),
            (false, 0, caps),
            None,
        )
        .expect("ack");
}

/// A device that would compare by identity alone does not rejoin a chain
/// that enabled the key.
#[test]
fn a_device_without_the_rank_is_refused_a_restore() {
    let b = ranked();
    let mut coord = seat("a", &b);
    coord.recovery.tickets.insert("t".to_string(), "c".to_string());
    recover_request(&mut coord, &b, vec![molt_core::chain::BLOCK_V2_CAP.to_string()]);
    assert_eq!(coord.session.notice, "recover-refused:c:c's device runs an older build");
    coord.session.notice.clear();
    let caps = vec![molt_core::chain::BLOCK_V2_CAP.to_string(), molt_core::chain::RANK_CAP.to_string()];
    recover_request(&mut coord, &b, caps);
    assert!(!coord.session.notice.starts_with("recover-refused"), "{}", coord.session.notice);
}

/// `name` holding `b`'s blocks below `cut`, then the cut (it prunes) and
/// one more block on it; returns the seat and the builder on the cut.
pub(super) fn pruned_and_extended(name: &str, b: &Builder, cut: &ChainBlock) -> (crate::State, Builder) {
    let mut st = seat(name, b);
    wire(&mut st, "b", 10, WorkspaceEvent::Committed(cut.clone()));
    assert!(st.chain.checkpoint_blob.is_some(), "pruned to the cut");
    let mut on_cut = b.clone();
    on_cut.push(cut.clone());
    let above = on_cut.commit(note(77), &["a", "b"]);
    wire(&mut st, "b", 11, WorkspaceEvent::Committed(above));
    (st, on_cut)
}

/// The first-cut residual of H = c + 1, closed: enabled by a vote, the
/// first cut after it races a lower card at its height. The seat pruned at
/// the cut keeps it, the card seat swaps onto it, and the pruned seat
/// reports its anchor as H.
#[test]
fn the_race_at_the_first_cut_after_the_vote_ends_on_the_cut() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", RANK_FEATURE, &["a", "b"]);
    let cut = next_cut(&b);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let (mut a, _) = pruned_and_extended("a", &b, &cut);
    assert_eq!(a.chain_sync().rank_since, cut.height, "a pruned holder reports its anchor");
    wire(&mut a, "c", 12, WorkspaceEvent::Committed(card.clone()));
    assert_eq!(a.chain.blocks.first().map(|x| x.height), Some(cut.height), "the anchor holds");
    let mut bs = seat("b", &b);
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(card));
    wire(&mut bs, "a", 11, WorkspaceEvent::Committed(cut.clone()));
    assert_eq!(tip(&bs), (cut.height, id_of(&b, &cut)), "the card seat takes the cut");
}

/// The original 5f field shape on a chain founded with the key: the race
/// at its first cut ends on the cut in both arrival orders.
#[test]
fn the_race_at_the_first_cut_ends_on_the_cut() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Committed(cut.clone()));
    wire(&mut a, "c", 11, WorkspaceEvent::Committed(card.clone()));
    let mut bs = seat("b", &b);
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(card));
    wire(&mut bs, "a", 11, WorkspaceEvent::Committed(cut.clone()));
    let want = (cut.height, id_of(&b, &cut));
    assert_eq!(tip(&a), want);
    assert_eq!(tip(&bs), want);
}

/// Review 4: the production shape. A seat pruned at an earlier cut ranks
/// a contest above its anchor from its cut state alone.
#[test]
fn a_seat_pruned_at_an_earlier_cut_ranks_above_it() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    let (mut a, on_cut) = pruned_and_extended("a", &b, &cut);
    assert!(a.chain.blocks.iter().all(|x| !matches!(x.change, ChainChange::Genesis { .. })), "no genesis held");
    assert_eq!(a.chain_sync().rank_since, 1, "the cut state names the founding");
    let restore = restore_of_c(&on_cut, &"dd".repeat(32));
    let card = card_beside(&on_cut, &restore, true, &["b", "c"]);
    wire(&mut a, "c", 12, WorkspaceEvent::Committed(card));
    wire(&mut a, "b", 13, WorkspaceEvent::Committed(restore.clone()));
    assert_eq!(tip(&a), (restore.height, id_of(&on_cut, &restore)));
}

/// Review 4: a cut held with only m signatures is not class 0; the lower
/// card keeps its height.
#[test]
fn a_cut_with_m_signatures_ranks_as_any_block() {
    let b = ranked();
    let full = next_cut(&b);
    let short = b.seal(full.height, full.change.clone(), &["a", "b"]);
    let card = card_beside(&b, &short, true, &["b", "c"]);
    let mut bs = seat("b", &b);
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(card.clone()));
    wire(&mut bs, "a", 11, WorkspaceEvent::Committed(short));
    assert_eq!(tip(&bs), (card.height, id_of(&b, &card)));
}

/// Review 4: without the key a pruned anchor and a lower card are a split,
/// marked as today.
#[test]
fn without_the_key_a_pruned_anchor_marks_the_split() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let (mut a, _) = pruned_and_extended("a", &b, &cut);
    let sent = a.next_seq;
    wire(&mut a, "c", 12, WorkspaceEvent::Committed(card));
    assert!(a.chain.diverged.contains_key("c"));
    assert_eq!(a.next_seq, sent, "nothing served: no rank claims the anchor");
}

/// Review 4: two cuts at one height are one class; the identity decides.
#[test]
fn two_cuts_at_one_height_fall_through_to_the_identity() {
    let b = ranked();
    let cut = next_cut(&b);
    let ChainChange::Checkpoint { upto, .. } = cut.change else {
        panic!("a cut");
    };
    let other = b.seal(cut.height, ChainChange::Checkpoint { upto, state_hash: "00".repeat(32) }, &SEATS);
    let card = card_beside(&b, &cut, true, &["b", "c"]);
    let a = seat("a", &b);
    assert_eq!(a.rank_decides(cut.height, &cut, &other), None);
    assert_eq!(a.rank_decides(cut.height, &cut, &card), Some(std::cmp::Ordering::Less));
    // a seat pruned at one of them claims its anchor over the card only
    let (pruned, _) = pruned_and_extended("a", &b, &cut);
    assert!(!pruned.anchor_cut_holds(&other));
    assert!(pruned.anchor_cut_holds(&card));
}

/// Re-review 2: a request (or a relay's replay of it) leaves the seat's
/// capabilities to the seal; the enabling vote waits for the open card.
#[test]
fn a_restore_request_holds_the_vote_and_leaves_the_capabilities() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let (mut coord, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let all = vec![
        molt_core::chain::BLOCK_V2_CAP.to_string(),
        molt_core::chain::RANK_CAP.to_string(),
        molt_core::chain::RESTORE_CONSENT_V2_CAP.to_string(),
    ];
    for m in ["b", "c"] {
        coord.active.as_mut().expect("active").prefs.seat_caps.insert(m.to_string(), all.clone());
    }
    assert_eq!(coord.rank_not_ready(), None);
    coord.recovery.tickets.insert("t".to_string(), "c".to_string());
    for _ in 0..2 {
        recover_request(&mut coord, &b, vec![molt_core::chain::BLOCK_V2_CAP.to_string()]);
    }
    assert!(!coord.session.notice.starts_with("recover-refused"), "{}", coord.session.notice);
    assert_eq!(coord.rank_not_ready().as_deref(), Some(super::RESTORE_OPEN));
    assert_eq!(coord.active.as_ref().expect("active").prefs.seat_caps.get("c"), Some(&all));
}

#[test]
fn vault_rotation_requires_restore_device_support() {
    let names = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&names, 2, &[BLOCK_V2_FEATURE, "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
    let mut coord = genesis_seat("a", &b, b.blocks.clone());
    coord.recovery.tickets.insert("t".to_string(), "c".to_string());
    let mut caps = vec![molt_core::chain::BLOCK_V2_CAP.to_string()];
    recover_request(&mut coord, &b, caps.clone());
    assert_eq!(coord.session.notice, "recover-refused:c:c's device runs an older build");
    coord.session.notice.clear();
    caps.push(molt_core::chain::VAULT_ROTATION_CAP.to_string());
    recover_request(&mut coord, &b, caps);
    assert!(!coord.session.notice.starts_with("recover-refused"), "{}", coord.session.notice);
}
