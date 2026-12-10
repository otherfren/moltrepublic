// SPDX-License-Identifier: GPL-3.0-or-later

//! The automatic evidence exchange (`docs_archive/chain/chain_rescue_plan.md`
//! §5a) on live seats, without the relay: the parts go in as the seat
//! inbox hands them over.

use super::branch_tests::fork;
use super::test_support::genesis_seat;
use super::*;
use molt_core::{HealLoop, MoltError, Reply};

const PK: [(&str, &str); 3] = [("a", "a1"), ("b", "b2"), ("c", "c3")];

fn pk(m: &str) -> String {
    PK.iter().find(|(n, _)| *n == m).map(|(_, p)| p.repeat(32)).expect("a seat")
}

/// Every seat addresses every other by its own key.
fn keyed(st: &mut State) {
    for (m, _) in PK {
        st.chain.anchors.insert(m.to_string(), pk(m));
    }
}

/// `from`'s offer to `to`, delivered part by part.
fn deliver(from: &State, to: &mut State, peer: &str) -> String {
    let (offer, parts, _) = from.evidence_for(peer).expect("an offer");
    let total = u32::try_from(parts.len()).expect("few");
    keyed(to);
    for (i, data) in parts.into_iter().enumerate() {
        let index = u32::try_from(i).expect("few");
        to.cmd_net_evidence_part(&pk(&from.member()), &from.republic_id(), &offer, (index, total), data).expect("ack");
    }
    offer
}

fn head(st: &State) -> u64 {
    st.chain.head.as_ref().map_or(0, |h| h.height)
}

/// What `evidence_adopt` answered.
fn adopted(reply: Reply) -> (String, u64) {
    match reply {
        Reply::EvidenceAdopted { outcome, fork } => (outcome, fork),
        other => panic!("unexpected {other:?}"),
    }
}

fn mark_diverged(st: &mut State, peer: &str) {
    st.chain.diverged.insert(peer.to_string(), molt_core::ChainDivergence { peer: peer.to_string(), since_height: 1, seen_ts: 0 });
}

/// The block at `h` of `b`'s chain.
fn id_at(b: &super::test_support::Builder, h: usize) -> String {
    block_id(&b.republic_id, &b.blocks[h], b.v2_from)
}

fn card_at(b: &super::test_support::Builder, h: usize) -> u64 {
    match &b.blocks[h].change {
        ChainChange::Applied { proposal_id, .. } => *proposal_id,
        other => panic!("not a card: {other:?}"),
    }
}

/// [`fork`] with both branches two blocks above the fork at 1, ranked by
/// the fork rule: `(winner, loser, winner's seat, loser's seat)`.
fn ranked_split() -> (super::test_support::Builder, super::test_support::Builder, &'static str, &'static str) {
    let (x, mut y) = fork();
    y.commit_applied(301, &["b", "c"]);
    if id_at(&x, 2) < id_at(&y, 2) {
        (x, y, "a", "c")
    } else {
        (y, x, "c", "a")
    }
}

/// `holder` (on `own`) takes `sender`'s branch as evidence.
fn evidence_of_branch(sender: &mut State, holder: &mut State) {
    mark_diverged(sender, &holder.member());
    keyed(sender);
    let to = holder.member();
    deliver(sender, holder, &to);
    assert_eq!(holder.seat_evidence(&sender.member()).kind, "other-branch");
}

/// A seat that is merely behind on the same branch: the evidence extends
/// its chain; held while adopting is blocked (evicted here), one
/// confirmation catches it up once it is not, nothing drops.
#[test]
fn a_stuck_seat_adopts_what_extends_its_chain() {
    let (x, _) = fork();
    let a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    let mut a = a;
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    b.delivery.evicted = true;
    deliver(&a, &mut b, "b");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.kind.as_str(), seen.blocks, seen.from_height), ("ready", "extends", 2, 2));
    assert_eq!(head(&b), 1, "held, not adopted");
    b.delivery.evicted = false;
    assert_eq!(adopted(b.cmd_evidence_adopt("a").expect("adopt")), ("extended".to_string(), 2));
    assert_eq!(head(&b), head(&a));
    assert_eq!(b.seat_evidence("a").inbound, "adopted");
}

/// D3: another branch goes to the fork rule like delivered blocks; when
/// it wins, this seat re-bases at once and the displaced card is a vote
/// again.
#[test]
fn adopting_a_winning_branch_rebases() {
    let (win, lose, w, l) = ranked_split();
    let mut sender = genesis_seat(w, &win, win.blocks.clone());
    let mut holder = genesis_seat(l, &lose, lose.blocks.clone());
    let displaced = card_at(&lose, 2);
    holder.proposals.get_mut(&displaced).expect("card").by = l.to_string();
    evidence_of_branch(&mut sender, &mut holder);
    assert_eq!(adopted(holder.cmd_evidence_adopt(w).expect("adopt")), ("rebased".to_string(), 2));
    assert_eq!(holder.chain.blocks, win.blocks, "theirs");
    assert_eq!(holder.proposals[&displaced].state, ProposalState::Proposed, "the displaced card is open again");
    assert_eq!(holder.seat_evidence(w).inbound, "adopted");
    assert!(holder.chain.fork_candidates.is_empty());
}

/// D3: when this chain wins, nothing changes; the offer is finished and
/// the sender is marked as on another branch, as a delivery would.
#[test]
fn adopting_a_losing_branch_changes_nothing() {
    let (win, lose, w, l) = ranked_split();
    let mut sender = genesis_seat(l, &lose, lose.blocks.clone());
    let mut holder = genesis_seat(w, &win, win.blocks.clone());
    evidence_of_branch(&mut sender, &mut holder);
    let offer = holder.chain.evidence.inbound[l].offer.clone();
    assert_eq!(adopted(holder.cmd_evidence_adopt(l).expect("adopt")), ("kept".to_string(), 2));
    assert_eq!(holder.chain.blocks, win.blocks, "unchanged");
    assert!(holder.chain.evidence.finished.contains(&offer), "the offer is finished");
    assert_eq!(holder.seat_evidence(l).inbound, "kept");
    assert!(holder.chain.diverged.contains_key(l), "the sender is on another branch");
    assert_eq!(holder.branch_status_view().forks.len(), 1, "the kept evidence still shows");
    assert!(holder.chain.fork_candidates.is_empty());
    assert!(holder.chain.heal_loops.is_empty(), "no heal round: the run links");
    deliver(&sender, &mut holder, w);
    assert_eq!(holder.seat_evidence(l).inbound, "kept", "a replay stays finished");
}

/// D3, the "same rule" pin: one fork, both directions, the run delivered
/// block by block in both orders or adopted at once - same head, same
/// fork decision.
#[test]
fn adopt_and_wire_delivery_reach_the_same_head() {
    let (win, lose, w, l) = ranked_split();
    for (own, theirs, me, peer) in [(&lose, &win, l, w), (&win, &lose, w, l)] {
        let run = theirs.blocks[2..].to_vec();
        let mut by_adopt = genesis_seat(me, own, own.blocks.clone());
        let (outcome, _) = by_adopt.adopt_branch(peer, run.clone());
        for order in [run.clone(), run.iter().rev().cloned().collect()] {
            let mut by_wire = genesis_seat(me, own, own.blocks.clone());
            for (seq, b) in order.into_iter().enumerate() {
                by_wire.receive_block_at(peer, Some(10 + u64::try_from(seq).expect("few")), b);
            }
            assert_eq!(by_wire.chain.blocks, by_adopt.chain.blocks, "{me}: same chain");
            assert_eq!(by_wire.chain.fork_decisions, by_adopt.chain.fork_decisions, "{me}: as many decisions");
            let decided = |st: &State| st.chain.last_fork.as_ref().map(|f| (f.height, f.outcome.clone()));
            assert_eq!(decided(&by_wire), decided(&by_adopt), "{me}: the same decision");
            assert_eq!(decided(&by_adopt), Some((2, outcome.clone())), "{me}: the reply names it");
        }
    }
}

/// D3: a contender at the head runs the tip rule: theirs swaps in and the
/// rest of the run extends; ours stays and nothing is recorded.
#[test]
fn adopting_a_tip_contender_runs_the_tip_rule() {
    let (win, lose, w, l) = ranked_split();
    let mut holder = genesis_seat(l, &lose, lose.blocks[..3].to_vec());
    let displaced = card_at(&lose, 2);
    holder.proposals.get_mut(&displaced).expect("card").by = l.to_string();
    assert_eq!(holder.adopt_branch(w, win.blocks[2..].to_vec()), ("tip_swapped".to_string(), 2));
    assert_eq!(holder.chain.blocks, win.blocks, "swapped, then extended");
    assert_eq!(holder.proposals[&displaced].state, ProposalState::Proposed, "the displaced card is open again");
    let mut holder = genesis_seat(w, &win, win.blocks[..3].to_vec());
    assert_eq!(holder.adopt_branch(l, lose.blocks[2..].to_vec()), ("kept".to_string(), 2));
    assert_eq!(holder.chain.blocks, win.blocks[..3].to_vec(), "the tip stands");
    assert_eq!(holder.chain.fork_decisions, 0, "the tip rule records nothing when ours stays");
    assert!(holder.chain.fork_candidates.is_empty() && holder.chain.heal_loops.is_empty(), "no heal noise");
}

/// D3: a branch choice keeps its branch against adopted evidence, as it
/// does against delivered blocks.
#[test]
fn a_branch_choice_keeps_its_branch_against_adopted_evidence() {
    use super::branch_run_tests::{bundle_of, chosen, head_hash};
    super::branch::ARMED_HERE.with(|a| a.set(true));
    let (x, y) = fork();
    // keep the branch whose block at the fork has the HIGHER identity
    let ((keep, owner), (lose, loser)) = if id_at(&y, 2) < id_at(&x, 2) { ((x, "a"), (y, "c")) } else { ((y, "c"), (x, "a")) };
    let mut own = genesis_seat(owner, &keep, keep.blocks.clone());
    let mut b = genesis_seat("b", &keep, keep.blocks.clone());
    let mut other = genesis_seat(loser, &lose, lose.blocks.clone());
    own.import_bundle(&bundle_of(&other)).expect("the other branch");
    let tip = keep.blocks.len() - 1;
    let (id, digest) = chosen(&mut own, 1, &id_at(&keep, tip));
    b.import_bundle(&bundle_of(&own)).expect("b: the card");
    own.cmd_approve_branch(id, &digest, false).expect("owner");
    b.cmd_approve_branch(id, &digest, false).expect("b");
    let sig = b.chain.branch.file.cards[&id].sigs["b"].clone();
    own.receive_branch_sig(id, "b", &sig);
    let head = head_hash(&own);
    evidence_of_branch(&mut other, &mut own);
    assert_eq!(adopted(own.cmd_evidence_adopt(loser).expect("adopt")), ("chosen".to_string(), 2));
    assert_eq!(head_hash(&own), head, "the lower identity never displaces the choice");
}

/// D3: a run longer than the candidate buffer re-bases on its first part
/// and the rest extends from the run, not from the group.
#[test]
fn a_long_winning_run_extends_past_the_candidate_cap() {
    const CAP: usize = 4;
    let (mut x, mut y) = fork();
    y.commit_applied(301, &["b", "c"]);
    let (win, lose, w, l) = if id_at(&x, 2) < id_at(&y, 2) {
        for i in 0..8 {
            x.commit_applied(1_000 + i, &["a", "b"]);
        }
        (x, y, "a", "c")
    } else {
        for i in 0..8 {
            y.commit_applied(1_000 + i, &["b", "c"]);
        }
        (y, x, "c", "a")
    };
    let mut holder = genesis_seat(l, &lose, lose.blocks.clone());
    holder.chain.candidate_cap = Some(CAP);
    let run = win.blocks[2..].to_vec();
    assert!(run.len() > 2 * CAP, "well past the bound");
    assert_eq!(holder.adopt_branch(w, run), ("rebased".to_string(), 2));
    assert_eq!(holder.chain.blocks, win.blocks, "the whole run");
}

/// A forged block refuses the whole bundle; a damaged payload too.
#[test]
fn a_forged_or_damaged_bundle_is_refused() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    keyed(&mut b);
    let mut run = x.blocks[2..].to_vec();
    run[1].sigs[0].sig = "00".repeat(64);
    let payload = serde_json::to_string(&run).expect("json");
    let offer = molt_storage::content_hash(payload.as_bytes());
    b.cmd_net_evidence_part(&pk("a"), &b.republic_id(), &offer, (0, 1), payload.clone()).expect("ack");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.reason.as_str()), ("refused", "threshold"));
    assert_eq!(head(&b), 1);
    b.cmd_net_evidence_part(&pk("c"), &b.republic_id(), &"ab".repeat(32), (0, 1), payload).expect("ack");
    assert_eq!(b.seat_evidence("c").reason, "damaged");
}

/// Bounds: too many parts or an oversized part are refused at once.
#[test]
fn an_oversized_bundle_is_refused() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let rid = b.republic_id();
    b.cmd_net_evidence_part(&pk("a"), &rid, "o1", (0, 100_000), "x".to_string()).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "too large: use the file");
    let big = "x".repeat(evidence::PART_BYTES + 1);
    b.cmd_net_evidence_part(&pk("c"), &rid, "o2", (0, 2), big).expect("ack");
    assert_eq!(b.seat_evidence("c").inbound, "refused");
}

/// Only a roster seat's working anchor may send; another republic's
/// parts are ignored.
#[test]
fn a_non_member_cannot_send() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let rid = b.republic_id();
    b.cmd_net_evidence_part(&"ee".repeat(32), &rid, "o", (0, 1), "[]".to_string()).expect("ack");
    b.cmd_net_evidence_part(&pk("b"), &rid, "o", (0, 1), "[]".to_string()).expect("ack");
    b.cmd_net_evidence_part(&pk("a"), "elsewhere", "o", (0, 1), "[]".to_string()).expect("ack");
    assert!(b.chain.evidence.inbound.is_empty(), "nothing held");
}

/// An adopted offer does not come back with a relay's replay.
#[test]
fn a_replayed_offer_stays_finished() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    deliver(&a, &mut b, "b");
    assert_eq!(b.seat_evidence("a").inbound, "adopted", "on arrival");
    deliver(&a, &mut b, "b");
    assert_eq!(b.seat_evidence("a").inbound, "adopted");
    let e = b.cmd_evidence_adopt("a").expect_err("once");
    assert!(matches!(e, MoltError::Branch(w) if w == "nothing to adopt"));
}

/// When an automatic offer is due: a peer stuck in a catch-up this seat
/// serves without progress - never plain lag, never a diverged peer (its
/// anchor may sit on the other branch), and once per range: not again
/// until the peer's own head passed what was offered (M4, L1).
#[test]
fn an_offer_is_due_only_where_the_normal_path_fails() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    a.chain.peer_heights.insert("b".to_string(), 1);
    assert!(a.evidence_due(1_000).is_empty(), "plain lag is the catch-up's");
    a.chain.heal_loops.push(HealLoop {
        peer: "b".to_string(),
        asker: false,
        height: 2,
        key: "k".to_string(),
        rounds: super::sync::HEAL_LOOP_ROUNDS,
        since: 1,
        rule: String::new(),
        loud: false,
    });
    a.chain.diverged.insert("c".to_string(), molt_core::ChainDivergence { peer: "c".to_string(), since_height: 1, seen_ts: 0 });
    assert_eq!(a.evidence_due(1_000), vec!["b".to_string()], "a diverged peer waits for a manual offer");
    assert!(a.seat_evidence("c").anchor_outdated, "and says why");
    a.note_auto_offer("b", 1_000);
    for h in [2, 1, 2, 0] {
        a.chain.peer_heights.insert("b".to_string(), h);
        assert!(a.evidence_due(1_000).is_empty(), "a peer cannot re-trigger by its claims: {h}");
    }
    a.chain.peer_heights.insert("b".to_string(), 3);
    assert_eq!(a.evidence_due(1_000), vec!["b".to_string()], "past the offered range");
}

/// H1: a want is deduplicated, capped at the offer, bounded per offer and
/// by bytes.
#[test]
fn a_want_cannot_amplify() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    a.chain.peer_heights.insert("b".to_string(), 0);
    keyed(&mut a);
    a.chain.evidence.no_net = true;
    a.cmd_evidence_offer("b").expect("offer");
    let offer = a.chain.evidence.out["b"].offer.clone();
    let rid = a.republic_id();
    let first = a.chain.evidence.out["b"].parts[0].len();
    let base = a.chain.evidence.out["b"].bytes;
    a.cmd_net_evidence_want(&pk("b"), &rid, &offer, &[0; 10_000]).expect("ack");
    assert_eq!(a.chain.evidence.out["b"].bytes, base + first, "one part, once");
    a.cmd_net_evidence_want(&pk("b"), &rid, &offer, &[7_000, 9_999]).expect("ack");
    assert_eq!(a.chain.evidence.out["b"].bytes, base + first, "beyond the offer is nothing");
    for _ in 0..10 {
        a.cmd_net_evidence_want(&pk("b"), &rid, &offer, &[0]).expect("ack");
    }
    assert!(a.chain.evidence.out["b"].bytes <= 4 * base, "a byte budget per offer");
    assert!(a.chain.evidence.out["b"].wants <= 3, "a want budget per offer");
}

/// H2: on a v1 chain an own block with a junk attestation, or another
/// honest m-subset of it, is the block this seat holds - never a fork.
#[test]
fn a_signature_variant_of_an_own_block_is_held() {
    let (x, _) = super::branch_tests::fork_v1();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let rid = b.republic_id();
    let mut junk = x.blocks[2].clone();
    junk.sigs.push(RosterAttestation { member: "c".to_string(), sig: "00".repeat(64) });
    let mut subset = x.blocks[2].clone();
    subset.sigs = x.seal(2, subset.change.clone(), &["b", "c"]).sigs;
    for (i, variant) in [junk, subset].into_iter().enumerate() {
        let payload = serde_json::to_string(&vec![variant]).expect("json");
        let offer = molt_storage::content_hash(payload.as_bytes());
        let from = if i == 0 { "a" } else { "c" };
        b.cmd_net_evidence_part(&pk(from), &rid, &offer, (0, 1), payload).expect("ack");
        assert_eq!(b.seat_evidence(from).inbound, "", "nothing new from {from}");
    }
    assert!(b.chain.branch.file.evidence.is_empty(), "no phantom fork");
}

/// H2: a held prefix (as a variant) plus a new suffix extends.
#[test]
fn a_variant_prefix_with_a_new_suffix_extends() {
    let (x, _) = super::branch_tests::fork_v1();
    let mut b = genesis_seat("b", &x, x.blocks[..3].to_vec());
    keyed(&mut b);
    let mut variant = x.blocks[2].clone();
    variant.sigs.push(RosterAttestation { member: "c".to_string(), sig: "00".repeat(64) });
    let run = vec![variant, x.blocks[3].clone()];
    let payload = serde_json::to_string(&run).expect("json");
    let offer = molt_storage::content_hash(payload.as_bytes());
    b.cmd_net_evidence_part(&pk("a"), &b.republic_id(), &offer, (0, 1), payload).expect("ack");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.kind.as_str()), ("adopted", "extends"));
    assert_eq!(b.chain.blocks, x.blocks, "the one new block, on the held prefix");
    assert!(b.chain.branch.file.evidence.is_empty());
}

/// M1: a head that moved since arrival is re-checked at adopt - a block
/// of another branch at that height turns the bundle stale, nothing is
/// fed to the fork rule.
#[test]
fn adopt_rechecks_against_the_current_head() {
    let (x, y) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    // held: an evicted seat does not adopt on arrival
    b.delivery.evicted = true;
    deliver(&a, &mut b, "b");
    b.delivery.evicted = false;
    assert_eq!(b.seat_evidence("a").inbound, "ready");
    b.receive_block_from("c", y.blocks[2].clone());
    let held = b.chain.head.clone();
    let e = b.cmd_evidence_adopt("a").expect_err("stale");
    assert_eq!(e.to_string(), "branch: stale: the chain moved");
    assert_eq!(b.chain.head, held);
    assert_eq!(b.seat_evidence("a").kind, "other-branch", "re-judged");
    b.delivery.evicted = true;
    assert!(b.cmd_evidence_adopt("a").is_err(), "an evicted seat adopts nothing");
}

/// M2: a refused or incomplete offer is not final - a new pass of the
/// same payload is judged again.
#[test]
fn a_new_pass_reopens_a_refused_offer() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    // a believes b is further than it is: the run does not link yet
    a.chain.peer_heights.insert("b".to_string(), 2);
    keyed(&mut a);
    deliver(&a, &mut b, "b");
    assert_eq!(b.seat_evidence("a").reason, "does not link to this chain");
    b.receive_block_from("a", x.blocks[2].clone());
    deliver(&a, &mut b, "b");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.kind.as_str()), ("adopted", "extends"));
    assert_eq!(head(&b), head(&a));
}

/// M2 + the re-ask: a missing part is asked for a bounded number of
/// times, then the entry is incomplete but keeps its parts; a new pass
/// completes it.
#[test]
fn a_missing_part_is_asked_then_a_new_pass_completes() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..1].to_vec());
    a.chain.peer_heights.insert("b".to_string(), 0);
    keyed(&mut a);
    keyed(&mut b);
    let (offer, _, _) = a.evidence_for("b").expect("offer");
    let payload: String = serde_json::to_string(&x.blocks[1..].to_vec()).expect("json");
    assert_eq!(molt_storage::content_hash(payload.as_bytes()), offer);
    let (one, two) = payload.split_at(payload.len() / 2);
    let rid = b.republic_id();
    b.chain.evidence.no_net = true;
    b.presence.clock_override = Some(1_000);
    b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (1, 2), two.to_string()).expect("ack");
    for round in 1..=4u64 {
        b.presence.clock_override = Some(1_000 + 31 * round);
        b.evidence_tick(1_000 + 31 * round);
    }
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.reason.as_str(), seen.in_parts), ("refused", "incomplete", 1));
    b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (0, 2), one.to_string()).expect("ack");
    assert_eq!(b.seat_evidence("a").inbound, "adopted", "the kept part plus the new pass");
    assert_eq!(head(&b), head(&a));
}

/// M3, after the fix round: evidence already held is not written again -
/// a different offer at the same head IS judged (the corrected bundle
/// cures), but a run this seat holds is not written twice.
#[test]
fn judging_is_bounded_per_sender_and_head() {
    let (x, y) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut c = genesis_seat("c", &y, y.blocks.clone());
    a.chain.peer_heights.insert("c".to_string(), 1);
    keyed(&mut a);
    deliver(&a, &mut c, "c");
    assert_eq!(c.seat_evidence("a").kind, "other-branch");
    c.cmd_evidence_dismiss("a").expect("dismiss");
    c.chain.branch.disk = None;
    a.chain.peer_heights.insert("c".to_string(), 0);
    deliver(&a, &mut c, "c");
    assert!(c.chain.branch.disk.is_none(), "nothing new, nothing written");
    assert_eq!(c.seat_evidence("a").kind, "other-branch", "judged again, nothing new to write");
}

/// Finding 2 of the fix round: a non-transient refusal (the payload is
/// dropped) does not spend the head - the corrected offer from the same
/// sender is judged at the same head, and only a later offer past the
/// per-head budget is refused.
#[test]
fn a_corrected_offer_is_judged_at_the_same_head() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    keyed(&mut b);
    // the head stands: nothing is adopted on arrival
    b.delivery.evicted = true;
    let rid = b.republic_id();
    let from = &pk("a");
    // a forged run: refused whole (the payload is dropped)
    let mut run = x.blocks[2..].to_vec();
    run[1].sigs[0].sig = "00".repeat(64);
    let forged = serde_json::to_string(&run).expect("json");
    let o1 = molt_storage::content_hash(forged.as_bytes());
    b.cmd_net_evidence_part(from, &rid, &o1, (0, 1), forged).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "threshold");
    // the corrected bundle, same head: judged
    let good = serde_json::to_string(&x.blocks[2..].to_vec()).expect("json");
    let o2 = molt_storage::content_hash(good.as_bytes());
    b.cmd_net_evidence_part(from, &rid, &o2, (0, 1), good).expect("ack");
    assert_eq!(b.seat_evidence("a").inbound, "ready", "the corrected bundle is judged");
    // a third distinct offer is still within the per-head budget
    let single = serde_json::to_string(&vec![x.blocks[2].clone()]).expect("json");
    let o3 = molt_storage::content_hash(single.as_bytes());
    b.cmd_net_evidence_part(from, &rid, &o3, (0, 1), single).expect("ack");
    assert_eq!(b.seat_evidence("a").kind, "extends");
    // past the budget, the same head spends nothing
    let another = serde_json::to_string(&vec![x.blocks[3].clone()]).expect("json");
    let o4 = molt_storage::content_hash(another.as_bytes());
    b.cmd_net_evidence_part(from, &rid, &o4, (0, 1), another).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "one bundle per head");
}

/// Finding 1 of the fix round: a kept payload (`does not link` kept its
/// bytes) is re-judged at most a bounded number of times per head - part-0
/// spam cannot run hash + JSON parse over 4 MiB on every arrival.
#[test]
fn rejudging_a_kept_payload_is_bounded() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    // a believes b is further than it is: the run does not link, the
    // payload is kept for a cure
    a.chain.peer_heights.insert("b".to_string(), 2);
    keyed(&mut a);
    keyed(&mut b);
    let offer = deliver(&a, &mut b, "b");
    assert_eq!(b.seat_evidence("a").reason, "does not link to this chain");
    let rid = b.republic_id();
    let from = &pk("a");
    // the first re-judges are within the budget, the refusal stays honest
    for _ in 0..2 {
        b.cmd_net_evidence_part(from, &rid, &offer, (0, 1), String::new()).expect("ack");
        assert_eq!(b.seat_evidence("a").reason, "does not link to this chain");
    }
    // then the re-judge itself is refused
    b.cmd_net_evidence_part(from, &rid, &offer, (0, 1), String::new()).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "one bundle per head");
    b.cmd_net_evidence_part(from, &rid, &offer, (0, 1), String::new()).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "one bundle per head", "stays spent");
}

/// Finding 4 of the fix round: `max_parts` assumes the worst-case JSON
/// escaping; the bound that holds is the sum of the parts' DECODED
/// lengths against the offer cap - a hostile seat stores 4 MiB, not ~6x
/// that.
#[test]
fn storing_parts_is_bounded_by_the_offer_cap() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let rid = b.republic_id();
    let total = 200u32; // within the part-count bound
    let part = "x".repeat(evidence::PART_BYTES);
    for i in 0..total {
        b.cmd_net_evidence_part(&pk("a"), &rid, "o", (i, total), part.clone()).expect("ack");
        if b.seat_evidence("a").inbound != "receiving" {
            break;
        }
    }
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.reason.as_str()), ("refused", "too large: use the file"));
    assert_eq!(seen.in_parts, 0, "the stored parts are dropped");
}

/// Finding 5 of the fix round: `in_parts` counts what arrived - a held
/// bundle reads `total` of `total`, not 0 of `total`.
#[test]
fn the_seat_table_counts_arrived_parts() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    keyed(&mut b);
    let payload: String = serde_json::to_string(&x.blocks[2..].to_vec()).expect("json");
    let offer = molt_storage::content_hash(payload.as_bytes());
    let (one, two) = payload.split_at(payload.len() / 2);
    let rid = b.republic_id();
    b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (0, 2), one.to_string()).expect("ack");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.in_parts, seen.in_total), ("receiving", 1, 2));
    b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (1, 2), two.to_string()).expect("ack");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.in_parts, seen.in_total, seen.kind.as_str()), ("adopted", 2, 2, "extends"));
}

/// Finding 5 of the fix round: one session event per offer state change -
/// the first part opens the entry, the last closes it, a duplicate is
/// silent.
#[test]
fn one_emission_per_offer_state_change() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let payload = "x".repeat(100_000);
    let offer = molt_storage::content_hash(payload.as_bytes());
    let parts = evidence::split_parts(&payload);
    assert!(parts.len() >= 4, "a few parts");
    let total = u32::try_from(parts.len()).expect("few");
    let rid = b.republic_id();
    let mut ev = b.subscribe_events();
    for (i, data) in parts.iter().enumerate() {
        let index = u32::try_from(i).expect("few");
        b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (index, total), data.clone()).expect("ack");
    }
    // a repeated part that is not part 0 changes nothing (part 0 would
    // reopen the refused entry: a state change of its own)
    b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (1, total), parts[1].clone()).expect("ack");
    assert_eq!(session_changed(&mut ev), 2, "first part opens, last part closes");
}

/// Finding 5 of the fix round: answering a want without a relay channel
/// does not reset an offer that was already `sent`.
#[test]
fn a_want_without_a_channel_leaves_a_sent_offer_alone() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    keyed(&mut a);
    a.chain.evidence.no_net = true;
    a.chain.evidence.out.insert(
        "b".to_string(),
        evidence::Outgoing { offer: "o".to_string(), parts: vec!["p".to_string()], state: "sent", ..Default::default() },
    );
    a.cmd_net_evidence_want(&pk("b"), &a.republic_id(), "o", &[0]).expect("ack");
    assert_eq!(a.seat_evidence("b").out, "sent");
}

/// Finding 3 of the fix round: the automatic offer latches only once the
/// send task started - a tick without a relay channel leaves the peer
/// due, says why in the seat table, and retries after a gap, not on
/// every tick.
#[test]
fn an_automatic_offer_latches_only_when_it_went_out() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    a.chain.peer_heights.insert("b".to_string(), 1);
    a.chain.heal_loops.push(HealLoop {
        peer: "b".to_string(),
        asker: false,
        height: 2,
        key: "k".to_string(),
        rounds: super::sync::HEAL_LOOP_ROUNDS,
        since: 1,
        rule: String::new(),
        loud: false,
    });
    keyed(&mut a);
    a.chain.evidence.no_net = true;
    let mut ev = a.subscribe_events();
    a.evidence_tick(1_000);
    assert_eq!(a.evidence_due(1_000), vec!["b".to_string()], "no relay channel: nothing latched");
    assert!(a.chain.evidence.auto_top.is_empty(), "the latch waits for the send");
    assert_eq!(
        (a.seat_evidence("b").out.as_str(), a.seat_evidence("b").reason.as_str()),
        ("refused", "no relay channel"),
        "the seat table says why"
    );
    a.evidence_tick(1_005);
    assert_eq!(session_changed(&mut ev), 1, "one attempt, retried later");
    a.evidence_tick(1_030);
    assert_eq!(session_changed(&mut ev), 1, "past the retry gap it tried again");
}

/// Finding 3 of the fix round: a peer the automatic offer is due to but
/// nothing can be built for - the seat table carries the refusal.
#[test]
fn the_status_says_why_no_offer_went_out() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    // b reports our own head: nothing to offer
    a.chain.peer_heights.insert("b".to_string(), 3);
    a.chain.heal_loops.push(HealLoop {
        peer: "b".to_string(),
        asker: false,
        height: 3,
        key: "k".to_string(),
        rounds: super::sync::HEAL_LOOP_ROUNDS,
        since: 1,
        rule: String::new(),
        loud: false,
    });
    keyed(&mut a);
    a.evidence_tick(1_000);
    assert_eq!(
        (a.seat_evidence("b").out.as_str(), a.seat_evidence("b").reason.as_str()),
        ("refused", "nothing to offer")
    );
    assert!(a.chain.evidence.auto_top.is_empty(), "nothing latched");
}

/// The `SessionChanged` events a test observed so far.
fn session_changed(ev: &mut tokio::sync::broadcast::Receiver<crate::Event>) -> usize {
    let mut n = 0;
    while let Ok(e) = ev.try_recv() {
        if matches!(e, crate::Event::SessionChanged { .. }) {
            n += 1;
        }
    }
    n
}

/// L1 test: the founding anchor of a restored seat is not its address.
#[test]
fn an_old_anchor_after_a_known_restore_is_refused() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    b.chain.anchors.insert("a".to_string(), "a9".repeat(32));
    b.cmd_net_evidence_part(&pk("a"), &b.republic_id(), "o", (0, 1), "[]".to_string()).expect("ack");
    assert!(b.chain.evidence.inbound.is_empty(), "the replaced device");
}

/// A replacement part shorter than the stored one is dropped, not
/// subtracted: no panic, `bytes` stays what is really stored.
#[test]
fn a_shorter_replacement_part_is_dropped() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let rid = b.republic_id();
    b.cmd_net_evidence_part(&pk("a"), &rid, "o", (0, 2), "x".repeat(1000)).expect("ack");
    b.cmd_net_evidence_part(&pk("a"), &rid, "o", (0, 2), "y".to_string()).expect("ack");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.in_parts), ("receiving", 1));
    assert_eq!(b.chain.evidence.inbound["a"].bytes, 1000, "what is really stored");
    // an identical resend is a duplicate and stores nothing twice
    b.cmd_net_evidence_part(&pk("a"), &rid, "o", (0, 2), "x".repeat(1000)).expect("ack");
    assert_eq!(b.chain.evidence.inbound["a"].bytes, 1000);
}

/// The reopen pass passes the same part bounds as a first part: a
/// malformed part 0 refuses instead of re-judging the kept payload.
#[test]
fn the_reopen_pass_is_bounded_too() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    // a believes b is further than it is: the run does not link, the
    // payload is kept
    a.chain.peer_heights.insert("b".to_string(), 2);
    keyed(&mut a);
    keyed(&mut b);
    let offer = deliver(&a, &mut b, "b");
    assert_eq!(b.seat_evidence("a").reason, "does not link to this chain");
    // a malformed part 0: refused by the part bounds, the kept payload
    // waits for a well-formed pass
    b.cmd_net_evidence_part(&pk("a"), &b.republic_id(), &offer, (0, 0), String::new()).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "too large: use the file");
    // a well-formed part 0 still re-judges
    b.cmd_net_evidence_part(&pk("a"), &b.republic_id(), &offer, (0, 1), String::new()).expect("ack");
    assert_eq!(b.seat_evidence("a").reason, "does not link to this chain");
}

/// An automatic offer that cannot be built is not rebuilt on every retry
/// gap: the refusal holds until the head or the peer's claimed height
/// moves, since both decide whether there is something to offer.
#[test]
fn an_unbuildable_offer_waits_for_the_head_or_the_peer_to_move() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks[..3].to_vec());
    // b reports our own head: nothing to offer
    a.chain.peer_heights.insert("b".to_string(), 2);
    a.chain.heal_loops.push(HealLoop {
        peer: "b".to_string(),
        asker: false,
        height: 2,
        key: "k".to_string(),
        rounds: super::sync::HEAL_LOOP_ROUNDS,
        since: 1,
        rule: String::new(),
        loud: false,
    });
    keyed(&mut a);
    a.chain.evidence.no_net = true;
    a.evidence_tick(1_000);
    assert_eq!(a.seat_evidence("b").reason, "nothing to offer");
    assert_eq!(a.chain.evidence.auto_tried.get("b"), Some(&1_000));
    // nothing moved: no second attempt
    a.evidence_tick(1_060);
    assert_eq!(a.seat_evidence("b").reason, "nothing to offer", "no rebuild at the same head and claim");
    assert_eq!(a.chain.evidence.auto_tried.get("b"), Some(&1_000), "not attempted again");
    // the peer's claim is corrected and the head stands: the offer builds now
    a.chain.peer_heights.insert("b".to_string(), 0);
    a.evidence_tick(1_120);
    assert_eq!(a.seat_evidence("b").reason, "no relay channel", "built once the claim moved");
    assert_eq!(a.chain.evidence.auto_tried.get("b"), Some(&1_120));
    // the peer claims our head again: refused, and held while nothing moves
    a.chain.peer_heights.insert("b".to_string(), 2);
    a.evidence_tick(1_180);
    assert_eq!(a.seat_evidence("b").reason, "nothing to offer");
    a.evidence_tick(1_240);
    assert_eq!(a.chain.evidence.auto_tried.get("b"), Some(&1_180), "held at the same head and claim");
    // the head moves: the offer is built again
    a.receive_block_from("c", x.blocks[3].clone());
    a.evidence_tick(1_300);
    assert_eq!(a.seat_evidence("b").reason, "no relay channel", "built once the head moved");
}

/// Bounds of a part: an index past the total, a zero total, a duplicate.
#[test]
fn malformed_parts_are_refused_and_duplicates_count_once() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    keyed(&mut b);
    let rid = b.republic_id();
    b.cmd_net_evidence_part(&pk("a"), &rid, "o1", (2, 2), "x".to_string()).expect("ack");
    assert_eq!(b.seat_evidence("a").inbound, "refused");
    b.cmd_net_evidence_part(&pk("c"), &rid, "o2", (0, 0), "x".to_string()).expect("ack");
    assert_eq!(b.seat_evidence("c").inbound, "refused");
    let _ = b.cmd_evidence_dismiss("a");
    b.cmd_net_evidence_part(&pk("a"), &rid, "o3", (0, 3), "x".to_string()).expect("ack");
    b.cmd_net_evidence_part(&pk("a"), &rid, "o3", (0, 3), "x".to_string()).expect("ack");
    assert_eq!(b.seat_evidence("a").in_parts, 1);
}

/// L3: parts are cut by their ENCODED size - quotes escape to two bytes.
#[test]
fn parts_are_sized_by_their_encoding() {
    let text = "\"".repeat(evidence::PART_BYTES);
    for p in evidence::split_parts(&text) {
        assert!(serde_json::to_string(&p).expect("json").len() <= evidence::PART_BYTES + 2);
    }
}

/// The parts of a payload with multi-byte text reassemble exactly.
#[test]
fn parts_cut_on_char_boundaries() {
    let text = "ä".repeat(evidence::PART_BYTES);
    let parts = evidence::split_parts(&text);
    assert!(parts.len() >= 2 && parts.iter().all(|p| p.len() <= evidence::PART_BYTES));
    assert_eq!(parts.concat(), text);
}

/// H2 in the file import too: a v1 signature variant of an own block in
/// a bundle is held, never kept as another branch.
#[test]
fn a_file_import_of_a_signature_variant_keeps_nothing() {
    let (x, _) = super::branch_tests::fork_v1();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    let a = genesis_seat("a", &x, x.blocks.clone());
    let mut bundle = a.branch_bundle();
    bundle.runs[0][1].sigs.push(RosterAttestation { member: "c".to_string(), sig: "00".repeat(64) });
    let json = serde_json::to_string(&bundle).expect("json");
    assert_eq!(b.import_bundle(&json).expect("imports"), (0, 0));
    assert!(b.chain.branch.file.evidence.is_empty());
}

/// L5: the finished offers are bounded.
#[test]
fn finished_offers_are_bounded() {
    let (x, _) = fork();
    let mut b = genesis_seat("b", &x, x.blocks.clone());
    for i in 0..1_000 {
        b.chain.evidence.inbound.insert("a".to_string(), evidence::Incoming { offer: format!("o{i}"), ..Default::default() });
        b.cmd_evidence_dismiss("a").expect("dismiss");
    }
    assert!(b.chain.evidence.finished.len() <= 256);
}

/// A heal loop this seat serves for `peer` without progress.
fn stuck(st: &mut State, peer: &str, height: u64) {
    st.chain.heal_loops.push(HealLoop {
        peer: peer.to_string(),
        asker: false,
        height,
        key: "k".to_string(),
        rounds: super::sync::HEAL_LOOP_ROUNDS,
        since: 1,
        rule: String::new(),
        loud: false,
    });
}

/// `run` from `from` as one single-part offer, at the presence clock `now`.
fn offer_run(to: &mut State, from: &str, payload: &str, now: u64) -> String {
    to.presence.clock_override = Some(now);
    let offer = molt_storage::content_hash(payload.as_bytes());
    to.cmd_net_evidence_part(&pk(from), &to.republic_id(), &offer, (0, 1), payload.to_string()).expect("ack");
    offer
}

fn tick_at(st: &mut State, now: u64) {
    st.presence.clock_override = Some(now);
    st.evidence_tick(now);
}

/// E1, the field case: relay-replayed older bundles spend the judge
/// budget and the fresh one is refused; once the window refills the tick
/// judges the kept bundle and the seat reaches the sender's head.
#[test]
fn replayed_offers_spend_the_budget_until_the_window_refills() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    keyed(&mut b);
    b.chain.evidence.no_net = true;
    for run in [&x.blocks[..1], &x.blocks[..2], &x.blocks[1..2]] {
        offer_run(&mut b, "a", &serde_json::to_string(run).expect("json"), 1_000);
    }
    deliver(&a, &mut b, "b");
    assert_eq!(b.seat_evidence("a").reason, "one bundle per head");
    tick_at(&mut b, 1_000 + evidence::JUDGE_REFILL_SECS - 1);
    assert_eq!((b.seat_evidence("a").reason.as_str(), head(&b)), ("one bundle per head", 1), "not before the window ends");
    tick_at(&mut b, 1_000 + evidence::JUDGE_REFILL_SECS);
    assert_eq!(head(&b), head(&a), "judged again and taken in");
}

/// E1, the bound: at most `JUDGE_MAX_PER_HEAD` evaluations per sender in
/// one window at a standing head; the tick judges a kept refusal once per
/// window, never on every tick.
#[test]
fn the_judge_budget_holds_within_the_window() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    // a believes b is further than it is: the run does not link, the
    // payload is kept
    a.chain.peer_heights.insert("b".to_string(), 2);
    keyed(&mut a);
    keyed(&mut b);
    b.chain.evidence.no_net = true;
    b.presence.clock_override = Some(1_000);
    let offer = deliver(&a, &mut b, "b");
    let rid = b.republic_id();
    for _ in 0..3 {
        b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (0, 1), String::new()).expect("ack");
    }
    let count = |st: &State| (st.chain.evidence.judged["a"].count, st.chain.evidence.judged["a"].since);
    assert_eq!(b.seat_evidence("a").reason, "one bundle per head", "the fourth is refused");
    assert_eq!(count(&b), (3, 1_000));
    for t in [1_001, 1_300, 1_599] {
        tick_at(&mut b, t);
    }
    assert_eq!(count(&b), (3, 1_000), "no tick judges inside the window");
    tick_at(&mut b, 1_600);
    assert_eq!(b.seat_evidence("a").reason, "does not link to this chain", "judged again");
    assert_eq!(count(&b), (1, 1_600), "a new window");
    for t in [1_601, 1_900, 2_199] {
        tick_at(&mut b, t);
    }
    assert_eq!(count(&b), (1, 1_600), "one evaluation per window from the tick");
    b.presence.clock_override = Some(2_199);
    for _ in 0..3 {
        b.cmd_net_evidence_part(&pk("a"), &rid, &offer, (0, 1), String::new()).expect("ack");
    }
    assert_eq!(count(&b), (3, 1_600), "passes spend the rest of the window");
    assert_eq!(b.seat_evidence("a").reason, "one bundle per head");
}

/// E2: a stuck peer that did not move is offered again after 600 s, then
/// 1200 s, capped at an hour; a head that passed the offer starts over.
#[test]
fn an_automatic_offer_repeats_on_a_backoff_while_the_peer_stands_still() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks[..3].to_vec());
    a.chain.peer_heights.insert("b".to_string(), 1);
    stuck(&mut a, "b", 2);
    let mut at = 1_000;
    a.note_auto_offer("b", at);
    for wait in [600, 1_200, 2_400, 3_600, 3_600] {
        assert!(a.evidence_due(at + wait - 1).is_empty(), "not before {wait}");
        assert_eq!(a.evidence_due(at + wait), vec!["b".to_string()], "after {wait}");
        at += wait;
        a.note_auto_offer("b", at);
    }
    a.chain.peer_heights.insert("b".to_string(), 2);
    assert_eq!(a.evidence_due(at + 1), vec!["b".to_string()], "past the offered range: at once");
    a.receive_block_from("c", x.blocks[3].clone());
    assert_eq!(head(&a), 3);
    at += 1;
    a.note_auto_offer("b", at);
    assert!(a.evidence_due(at + 599).is_empty());
    assert_eq!(a.evidence_due(at + 600), vec!["b".to_string()], "the backoff started over");
}

/// E2: a peer's changing claims below the offered range neither bring
/// the repeat earlier nor reset its backoff.
#[test]
fn a_peers_claims_do_not_bring_the_offer_earlier() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    a.chain.peer_heights.insert("b".to_string(), 1);
    stuck(&mut a, "b", 2);
    a.note_auto_offer("b", 1_000);
    for (t, h) in [(1_100, 0), (1_200, 2), (1_300, 1), (1_599, 2)] {
        a.chain.peer_heights.insert("b".to_string(), h);
        assert!(a.evidence_due(t).is_empty(), "claim {h} at {t}");
    }
    assert_eq!(a.evidence_due(1_600), vec!["b".to_string()]);
    a.note_auto_offer("b", 1_600);
    for h in [0, 2, 1, 2] {
        a.chain.peer_heights.insert("b".to_string(), h);
        assert!(a.evidence_due(2_799).is_empty(), "claim {h}");
    }
    assert_eq!(a.evidence_due(2_800), vec!["b".to_string()]);
}

/// E3: a bundle that extends this chain is taken in on arrival; another
/// branch still waits for `evidence_adopt`; an evicted or abandoned seat
/// takes nothing in and holds the bundle.
#[test]
fn an_extending_bundle_is_adopted_on_arrival() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    deliver(&a, &mut b, "b");
    assert_eq!(head(&b), head(&a), "no command");
    let seen = b.seat_evidence("a");
    assert_eq!((seen.inbound.as_str(), seen.kind.as_str()), ("adopted", "extends"));
    let (win, lose, w, l) = ranked_split();
    let mut sender = genesis_seat(w, &win, win.blocks.clone());
    let mut holder = genesis_seat(l, &lose, lose.blocks.clone());
    evidence_of_branch(&mut sender, &mut holder);
    assert_eq!(holder.seat_evidence(w).inbound, "ready");
    assert_eq!(holder.chain.blocks, lose.blocks, "another branch waits for the confirmation");
    for blocked in ["evicted", "abandoned"] {
        let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
        if blocked == "evicted" {
            b.delivery.evicted = true;
        } else {
            b.chain.branch.file.abandoned = Some(molt_core::branch::BranchAbandoned::default());
        }
        deliver(&a, &mut b, "b");
        assert_eq!(head(&b), 1, "{blocked}: nothing adopted");
        let seen = b.seat_evidence("a");
        assert_eq!((seen.inbound.as_str(), seen.kind.as_str()), ("ready", "extends"), "{blocked}: held");
    }
}

/// A sender this seat holds as diverged is not cleared by a replayed
/// bundle: the run waits for the confirmation.
#[test]
fn an_extending_bundle_of_a_diverged_sender_waits() {
    let (x, _) = fork();
    let mut a = genesis_seat("a", &x, x.blocks.clone());
    a.chain.peer_heights.insert("b".to_string(), 1);
    keyed(&mut a);
    let mut b = genesis_seat("b", &x, x.blocks[..2].to_vec());
    mark_diverged(&mut b, "a");
    deliver(&a, &mut b, "b");
    assert_eq!(head(&b), 1, "adopted from a diverged sender");
    assert!(b.chain.diverged.contains_key("a"), "the divergence was cleared");
    assert_eq!(b.seat_evidence("a").inbound, "ready");
}

#[test]
fn the_repeat_backoff_never_wraps() {
    for tries in [0, 1, 2, 3, 61, 62, 63, 64, u32::MAX] {
        let wait = super::evidence::AutoOffer { top: 0, at: 0, tries }.repeat_after();
        assert!((600..=3600).contains(&wait), "tries={tries}: {wait}");
    }
}
