// SPDX-License-Identifier: GPL-3.0-or-later

//! Claims of final blocks: how a seat comes back to the branch the others
//! hold, and what a claim never does.

use super::hold_tests::{five_final, ranked_hold, shows, stands};
use super::membership_tests::heard;
use super::rank_tests::{card_beside, id_of, note, ranked, seat, tip};
use super::test_support::*;
use super::*;
use molt_core::chain::{BLOCK_V2_FEATURE, FINAL_HOLD_FEATURE, RANK_FEATURE};
use molt_core::{HeightHash, WorkspaceEvent};

const FIVE: [&str; 5] = ["a", "b", "c", "d", "e"];

/// `from`'s head statement at `b`'s tip, claiming `held` as final.
fn states(st: &mut crate::State, from: &str, seq: u64, b: &Builder, held: Option<&ChainBlock>) {
    let top = b.blocks.last().expect("tip");
    let at = |x: &ChainBlock| HeightHash { height: x.height, hash: id_of(b, x) };
    let body = WorkspaceEvent::ChainRequest {
        from_height: top.height + 2,
        known: vec![at(top)],
        turn: None,
        held_final: held.map(at),
    };
    wire(st, from, seq, body);
}

/// Two branches of a 3-of-5 from height 2 on: X up to 5, and Y, `len`
/// blocks long, whose first block wins at one height.
fn split(len: u64) -> (Builder, Builder) {
    let mut x = Builder::new_with_features(&FIVE, 3, &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE], false);
    x.commit(note(1), &["a", "b", "c"]);
    let mut y = x.clone();
    let first = x.commit(note(700), &["a", "d", "e"]);
    let mut at_two = y.clone();
    y.push(card_beside(&at_two, &first, true, &["a", "b", "c"]));
    at_two.push(first);
    for id in 701..704 {
        x.commit(note(id), &["a", "d", "e"]);
    }
    for id in 801..800 + len {
        y.commit(note(id), &["a", "b", "c"]);
    }
    (x, y)
}

/// `from` serves `blocks` one by one from `seq` on; the next free seq.
fn serves<'a>(st: &mut crate::State, from: &str, seq: u64, blocks: impl IntoIterator<Item = &'a ChainBlock>) -> u64 {
    let mut seq = seq;
    for block in blocks {
        wire(st, from, seq, WorkspaceEvent::Committed(block.clone()));
        seq += 1;
    }
    seq
}

/// The three seats that hold X's tip as final say so.
fn claim_x(st: &mut crate::State, x: &Builder, seq: u64) {
    for from in ["a", "d", "e"] {
        states(st, from, seq, x, x.blocks.last());
    }
}

/// Enough claims bring a seat back although its branch wins at one height,
/// however long that branch is and in whatever order the run arrives.
#[test]
fn q_claims_bring_a_seat_back() {
    for len in [1, 3, 6] {
        for top_down in [false, true] {
            let (x, y) = split(len);
            let mut bs = seat("b", &y);
            claim_x(&mut bs, &x, 10);
            assert_eq!((tip(&bs).0, bs.final_height()), (len + 1, 0), "nothing of it is held yet");
            let mut run = x.blocks[2..].to_vec();
            if top_down {
                run.reverse();
            }
            serves(&mut bs, "a", 20, &run);
            let top = x.blocks.last().expect("tip");
            assert_eq!(tip(&bs), (5, id_of(&x, top)), "{len} {top_down}: on X");
            assert_eq!((bs.final_height(), bs.fire_height()), (5, 0), "final by the claims, no effect");
            assert!(bs.chain.fork_candidates.is_empty() && bs.chain.pending_blocks.is_empty());
        }
    }
}

/// One claim short of m the rule at one height stands.
#[test]
fn fewer_claims_do_not() {
    let (x, y) = split(3);
    let mut bs = seat("b", &y);
    for from in ["a", "d"] {
        states(&mut bs, from, 10, &x, x.blocks.last());
    }
    // a seat outside the roster is none
    states(&mut bs, "zz", 10, &x, x.blocks.last());
    serves(&mut bs, "a", 20, &x.blocks[2..]);
    assert_eq!(tip(&bs), (4, id_of(&y, y.blocks.last().expect("tip"))));
    assert_eq!(bs.final_height(), 0);
}

/// A run that does not hold the claimed block yet is not decided, and not
/// kept for ever either.
#[test]
fn a_run_waits_for_the_claimed_block() {
    let (x, y) = split(3);
    let mut bs = seat("b", &y);
    bs.presence.clock_override = Some(1_000);
    claim_x(&mut bs, &x, 10);
    serves(&mut bs, "a", 20, &x.blocks[2..4]);
    assert_eq!((tip(&bs).0, bs.chain.fork_candidates.len()), (4, 2), "waits");
    bs.chain_heal_tick();
    bs.presence.clock_override = Some(1_000 + 1_200);
    bs.chain_heal_tick();
    assert!(bs.chain.fork_candidates.is_empty(), "the wait ends");
    // the claimed branch is still taken when it comes whole
    serves(&mut bs, "d", 30, &x.blocks[2..]);
    assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")));
}

/// Claims raise F on the branch held here; an effect waits for the reports.
#[test]
fn a_claim_fires_no_effect() {
    let (x, _) = split(1);
    let mut bs = seat("b", &x);
    states(&mut bs, "a", 10, &x, x.blocks.last());
    states(&mut bs, "d", 10, &x, x.blocks.last());
    assert_eq!(bs.final_height(), 0, "two of three");
    states(&mut bs, "e", 10, &x, x.blocks.last());
    assert_eq!((bs.final_height(), bs.fire_height()), (5, 0), "c has shown nothing");
    assert!(!bs.is_final(5));
}

/// What is final here outranks every claim.
#[test]
fn a_seat_holding_final_ignores_claims() {
    let (x, y) = split(1);
    let mut bs = seat("b", &x);
    for from in ["a", "c", "d", "e"] {
        shows(&mut bs, from, 10, &x);
    }
    assert_eq!(bs.final_height(), 5);
    for from in ["a", "c", "d"] {
        states(&mut bs, from, 11, &y, y.blocks.last());
    }
    serves(&mut bs, "c", 12, &y.blocks[2..]);
    stands(&bs, &x, "c");
}

/// F rose with the run: the branch this seat left does not win it back,
/// also after the claims were withdrawn.
#[test]
fn a_yield_is_not_undone() {
    let (x, y) = split(3);
    let mut bs = seat("b", &y);
    claim_x(&mut bs, &x, 10);
    serves(&mut bs, "a", 20, &x.blocks[2..]);
    for from in ["a", "d", "e"] {
        states(&mut bs, from, 40, &x, None);
    }
    assert!(bs.chain.final_claims.is_empty(), "withdrawn");
    // the ask for what lies above the block just taken
    bs.chain.catchup_from = None;
    serves(&mut bs, "c", 50, &y.blocks[2..]);
    stands(&bs, &x, "c");
}

/// A branch refused while F stood on ours is no longer refused once F fell
/// (a human choice), so enough claims can still bring this seat to it.
#[test]
fn a_branch_refused_before_can_be_taken_later() {
    let (x, y) = split(3);
    let mut bs = seat("b", &y);
    for from in ["a", "c", "d", "e"] {
        shows(&mut bs, from, 10, &y);
    }
    serves(&mut bs, "a", 20, &x.blocks[2..]);
    stands(&bs, &y, "a");
    assert!(bs.chain.final_refused.contains(&id_of(&x, &x.blocks[3])));
    bs.adopt_chain(y.blocks[..2].to_vec());
    bs.adopt_chain(y.blocks.clone());
    assert_eq!(bs.final_height(), 1);
    claim_x(&mut bs, &x, 30);
    serves(&mut bs, "a", 40, &x.blocks[2..]);
    assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")));
    assert!(!bs.chain.final_refused.contains(&id_of(&x, &x.blocks[3])));
}

/// A final block this seat reached and lost in a crash is evidence enough.
#[test]
fn an_own_final_block_lost_in_a_crash_is_taken_back() {
    let (x, y) = split(3);
    let mut bs = seat("b", &y);
    let top = x.blocks.last().expect("tip");
    *bs.final_reached.borrow_mut() = Some((top.height, id_of(&x, top)));
    serves(&mut bs, "a", 20, &x.blocks[2..]);
    assert_eq!((tip(&bs), bs.final_height()), ((5, id_of(&x, top)), 5));
}

/// A request names the final block only while the hold is on.
#[test]
fn a_request_names_the_final_block() {
    let mut b = ranked_hold();
    let mut bs = seat("b", &b);
    five_final(&mut bs, &mut b);
    let top = b.blocks.last().expect("tip");
    assert_eq!(bs.held_final(), Some(HeightHash { height: 8, hash: id_of(&b, top) }));
    let mut b = ranked();
    let mut bs = seat("b", &b);
    five_final(&mut bs, &mut b);
    assert_eq!((bs.final_height(), bs.held_final()), (8, None));
}

/// 2-of-3, keyed. X: b's new device is restored at 4, above the split at
/// 2; Y wins at one height. `(X, Y, the new device's transport secret)`.
fn split_with_restore() -> (Builder, Builder, Vec<u8>) {
    let seats = ["a", "b", "c"];
    let mut x = Builder::new_with_features(&seats, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE], true);
    x.commit(note(1), &["a", "b"]);
    let mut y = x.clone();
    let first = x.seal(2, note(700), &["a", "b"]);
    y.push(card_beside(&x, &first, true, &["b", "c"]));
    x.push(first);
    x.commit(note(701), &["a", "b"]);
    let (sk, pk) = molt_net::nostr_identity(&[2; 32], "new device");
    x.commit_restored("b", &pk, &["a", "c"]);
    y.commit(note(801), &["b", "c"]);
    y.commit(note(802), &["b", "c"]);
    (x, y, sk.to_vec())
}

/// b's new device as the link of `coordinator` leaves it: the anchor only.
fn new_device(b: &Builder, sk: &[u8], coordinator: usize) -> crate::State {
    let mut st = genesis_seat("b", b, b.blocks[..1].to_vec());
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(sk.to_vec()),
        relays: Vec::new(),
        rotation_seed: [0; 32],
    });
    st.set_link_coordinator(Builder::seat_keys(coordinator).1);
    st
}

/// Whoever serves first: the new device ends on the branch of the seat
/// whose link restored it.
#[test]
fn a_new_device_follows_its_coordinator() {
    let (x, y, sk) = split_with_restore();
    let mut bs = new_device(&x, &sk, 0);
    serves(&mut bs, "c", 10, &y.blocks[1..]);
    states(&mut bs, "c", 20, &y, y.blocks.last());
    assert_eq!(tip(&bs).1, id_of(&y, y.blocks.last().expect("tip")), "c served first");
    states(&mut bs, "a", 10, &x, Some(&x.blocks[3]));
    serves(&mut bs, "a", 11, &x.blocks[2..]);
    assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")));
    assert_eq!(bs.final_height(), 3, "as far as a claimed it");
    assert!(!bs.delivery.link_coordinator.is_empty(), "the restore block is not final by the reports");
    serves(&mut bs, "c", 30, &y.blocks[2..]);
    assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")), "and stays there");
}

/// The seat that did not mint the link counts like any other.
#[test]
fn another_seats_claim_does_not_count_alone() {
    let (x, y, sk) = split_with_restore();
    let mut bs = new_device(&x, &sk, 2);
    serves(&mut bs, "c", 10, &y.blocks[1..]);
    states(&mut bs, "a", 10, &x, Some(&x.blocks[3]));
    serves(&mut bs, "a", 11, &x.blocks[2..]);
    assert_eq!((tip(&bs).1, bs.final_height()), (id_of(&y, y.blocks.last().expect("tip")), 0));
    states(&mut bs, "c", 20, &y, y.blocks.last());
    assert_eq!(bs.final_height(), 4, "its own coordinator's counts");
}

/// Once every seat showed the block that restored this device, the word of
/// one seat is one word again.
#[test]
fn the_coordinators_word_ends_at_the_own_restore_block() {
    let (mut x, _, sk) = split_with_restore();
    let mut bs = new_device(&x, &sk, 0);
    serves(&mut bs, "a", 10, &x.blocks[1..]);
    states(&mut bs, "a", 20, &x, Some(&x.blocks[3]));
    assert_eq!(bs.final_height(), 3);
    assert!(!bs.delivery.link_coordinator.is_empty());
    shows(&mut bs, "c", 10, &x);
    assert_eq!(bs.final_height(), 4);
    assert_eq!(bs.delivery.link_coordinator, "", "ended");
    let above = x.commit(note(702), &["a", "b"]);
    serves(&mut bs, "a", 21, [&above]);
    states(&mut bs, "a", 22, &x, Some(&above));
    assert_eq!((tip(&bs).0, bs.final_height()), (5, 4), "one claim of two");
}

/// A seat that parted at or below F cannot move a block here, so a restore
/// does not wait for it; an undecided fork still holds one back.
#[test]
fn a_final_split_does_not_block_a_restore() {
    for key in [true, false] {
        let mut b = if key { ranked_hold() } else { ranked() };
        let first = b.seal(4, note(700), &["a", "b"]);
        let rival = card_beside(&b, &first, !key, &["b", "c"]);
        let mut other = b.clone();
        other.push(rival);
        other.commit(note(900), &["b", "c"]);
        let mut bs = seat("b", &b);
        let seq = five_final(&mut bs, &mut b);
        serves(&mut bs, "c", seq, [&other.blocks[5]]);
        if key {
            serves(&mut bs, "c", seq + 1, [&other.blocks[4]]);
        } else {
            bs.chain.fork_candidates.clear();
        }
        heard(&mut bs, "c", 9_990, 10_000);
        assert!(bs.chain_unsettled(), "c is heard on another branch");
        assert_eq!(bs.restore_unsettled("a").is_none(), key);
        let run = other.commit(note(901), &["b", "c"]);
        bs.chain.fork_candidates.insert(run.height, run);
        assert!(bs.restore_unsettled("a").is_some(), "a fork is open");
    }
}
