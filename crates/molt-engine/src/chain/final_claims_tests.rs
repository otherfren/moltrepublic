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
    states_by(st, from, seq, b, held, false);
}

/// [`states`], the claim by its link's word or its own.
fn states_by(st: &mut crate::State, from: &str, seq: u64, b: &Builder, held: Option<&ChainBlock>, final_by_link: bool) {
    let top = b.blocks.last().expect("tip");
    let at = |x: &ChainBlock| HeightHash { height: x.height, hash: id_of(b, x) };
    let body = WorkspaceEvent::ChainRequest {
        from_height: top.height + 2,
        known: vec![at(top)],
        turn: None,
        held_final: held.map(at),
        final_by_link,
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
    assert!(bs.final_by_link(), "its own claim says so");
    shows(&mut bs, "c", 10, &x);
    assert_eq!(bs.final_height(), 4);
    assert_eq!((bs.delivery.link_coordinator.as_str(), bs.final_by_link()), ("", false), "ended");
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

/// Two branches of a 3-of-5 from 4 on, X up to 8 and Y one block long, and
/// a block at 2 that loses there.
fn split_above_a_loser() -> (Builder, Builder, ChainBlock) {
    let mut x = Builder::new_with_features(&FIVE, 3, &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE], false);
    x.commit(note(1), &["a", "b", "c"]);
    let below = x.clone();
    x.commit(note(2), &["a", "b", "c"]);
    let loser = card_beside(&below, &x.blocks[2], false, &["a", "b", "c"]);
    x.commit(note(3), &["a", "b", "c"]);
    let mut y = x.clone();
    let first = x.commit(note(700), &["a", "d", "e"]);
    y.push(card_beside(&y, &first, true, &["a", "b", "c"]));
    for id in 701..705 {
        x.commit(note(id), &["a", "d", "e"]);
    }
    (x, y, loser)
}

/// A block that leads nowhere, below the fork, does not hide the run the
/// claims name.
#[test]
fn a_lower_rival_hides_no_claimed_run() {
    let (x, y, loser) = split_above_a_loser();
    let mut bs = seat("b", &y);
    claim_x(&mut bs, &x, 10);
    let mut seq = 20;
    for block in &x.blocks[4..] {
        seq = serves(&mut bs, "c", seq, [&loser]);
        seq = serves(&mut bs, "a", seq, [block]);
    }
    assert_eq!(tip(&bs), (8, id_of(&x, x.blocks.last().expect("tip"))));
    assert!(bs.chain.fork_spares.is_empty());
}

/// Nor does a third branch that takes its places as they come.
#[test]
fn a_rival_at_the_same_heights_displaces_no_claimed_run() {
    for top_down in [false, true] {
        let (x, y, _) = split_above_a_loser();
        let mut z = y.clone();
        z.blocks.truncate(4);
        for id in 900..905 {
            z.commit(note(id), &["b", "c", "d"]);
        }
        let mut bs = seat("b", &y);
        claim_x(&mut bs, &x, 10);
        let mut pairs: Vec<_> = x.blocks[4..].iter().zip(&z.blocks[4..]).collect();
        if top_down {
            pairs.reverse();
        }
        let mut seq = 20;
        for (block, rival) in pairs {
            seq = serves(&mut bs, "a", seq, [block]);
            if tip(&bs).0 < 8 {
                seq = serves(&mut bs, "c", seq, [rival]);
            }
        }
        assert_eq!(tip(&bs), (8, id_of(&x, x.blocks.last().expect("tip"))), "{top_down}");
    }
}

/// A claim by a link's word is no second voice; it counts once every other
/// seat claims the block.
#[test]
fn a_claim_by_a_links_word_is_no_voice_of_its_own() {
    let seats = ["a", "b", "c", "d"];
    let mut x = Builder::new_with_features(&seats, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE], false);
    x.commit(note(1), &["a", "b"]);
    let mut y = x.clone();
    let first = x.commit(note(700), &["a", "d"]);
    y.push(card_beside(&y, &first, true, &["b", "c"]));
    x.commit(note(701), &["a", "d"]);
    let cases: [(&[(&str, bool)], bool); 5] = [
        (&[("a", false), ("d", true)], false),
        (&[("a", true), ("d", true)], false),
        (&[("a", false), ("d", false)], true),
        (&[("a", false), ("c", false), ("d", true)], true),
        (&[("a", false), ("c", true), ("d", true)], true),
    ];
    for (claims, counts) in cases {
        let mut away = seat("b", &y);
        let mut here = seat("b", &x);
        for (from, by_link) in claims {
            states_by(&mut away, from, 10, &x, x.blocks.last(), *by_link);
            states_by(&mut here, from, 10, &x, x.blocks.last(), *by_link);
        }
        serves(&mut away, "a", 20, &x.blocks[2..]);
        let on = if counts { &x } else { &y };
        assert_eq!(tip(&away).1, id_of(on, on.blocks.last().expect("tip")), "{claims:?}");
        assert_eq!(here.final_height(), if counts { 3 } else { 0 }, "{claims:?}");
    }
}

/// A run that passes the height of a final block this seat lost, without
/// that block, is not taken; the lost one still is.
#[test]
fn a_run_without_the_lost_final_block_is_not_taken() {
    let (x, y) = split(6);
    let mut bs = genesis_seat("b", &x, x.blocks[..3].to_vec());
    let top = x.blocks.last().expect("tip");
    *bs.final_reached.borrow_mut() = Some((top.height, id_of(&x, top)));
    let seq = serves(&mut bs, "c", 20, &y.blocks[2..]);
    serves(&mut bs, "c", seq, [&y.blocks[2]]);
    assert_eq!(tip(&bs), (2, id_of(&x, &x.blocks[2])));
    assert!(bs.chain.fork_candidates.is_empty());
    assert_eq!(bs.chain.refusals.back().map(|r| r.rule.as_str()), Some("final"));
    serves(&mut bs, "a", 20, &x.blocks[3..]);
    assert_eq!((tip(&bs), bs.final_height()), ((5, id_of(&x, top)), 5));
}

/// Without the key nobody's word stops the rule at one height.
#[test]
fn a_coordinators_claim_counts_only_with_the_key() {
    let mut x = Builder::new_with_features(&["a", "b", "c"], 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], true);
    x.commit(note(1), &["a", "b"]);
    let mut y = x.clone();
    let first = x.commit(note(700), &["a", "b"]);
    y.push(card_beside(&y, &first, true, &["b", "c"]));
    let (sk, _) = molt_net::nostr_identity(&[2; 32], "new device");
    let mut bs = new_device(&x, &sk, 0);
    serves(&mut bs, "a", 10, &x.blocks[1..]);
    let far = Some(HeightHash { height: 9_999, hash: "ff".repeat(32) });
    let known = vec![HeightHash { height: 2, hash: id_of(&x, &first) }];
    let body = WorkspaceEvent::ChainRequest { from_height: 4, known, turn: None, held_final: far, final_by_link: false };
    wire(&mut bs, "a", 20, body);
    serves(&mut bs, "c", 10, &y.blocks[2..]);
    assert_eq!(tip(&bs), (2, id_of(&y, &y.blocks[2])));
}

/// Enough claims do: the block that enables the key may still be on its way.
#[test]
fn a_run_waits_for_its_enabling_block() {
    let mut x = Builder::new_with_features(&FIVE, 3, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    x.commit(note(1), &["a", "b", "c"]);
    let mut y = x.clone();
    let first = x.commit(note(700), &["a", "d", "e"]);
    y.push(card_beside(&y, &first, true, &["a", "b", "c"]));
    x.commit_org(90, "set_features", FINAL_HOLD_FEATURE, &["a", "d", "e"]);
    let mut bs = seat("b", &y);
    claim_x(&mut bs, &x, 10);
    serves(&mut bs, "a", 20, [&x.blocks[2]]);
    assert_eq!((tip(&bs).1, bs.chain.fork_candidates.len()), (id_of(&y, &y.blocks[2]), 1), "waits");
    serves(&mut bs, "a", 21, [&x.blocks[3]]);
    assert_eq!(tip(&bs), (3, id_of(&x, &x.blocks[3])));
}

/// A 3-of-5 branch X that parts at 2 and Y, one block long there, whose first block wins at one height.
fn split_long(features: &[&str], len: u64) -> (Builder, Builder) {
    let mut x = Builder::new_with_features(&FIVE, 3, features, false);
    x.commit(note(1), &["a", "b", "c"]);
    let mut y = x.clone();
    let first = x.commit(note(700), &["a", "d", "e"]);
    y.push(card_beside(&y, &first, true, &["a", "b", "c"]));
    if !features.contains(&FINAL_HOLD_FEATURE) {
        x.commit(note(701), &["a", "d", "e"]);
        x.commit_org(90, "set_features", &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE].join(" "), &["a", "d", "e"]);
    }
    for id in 702..700 + len {
        x.commit(note(id), &["a", "d", "e"]);
    }
    (x, y)
}

const HOLD_KEYS: [&str; 3] = [BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE];

/// `block` with one more attestation that counts for nobody.
fn attested_otherwise(block: &ChainBlock, n: usize) -> ChainBlock {
    let mut b = block.clone();
    b.sigs.push(molt_core::RosterAttestation { member: format!("zz{n}"), sig: "00".into() });
    b
}

/// Blocks attested in two ways form one path, not one for each choice: the
/// work grows with the blocks held.
#[test]
fn blocks_attested_twice_form_one_path() {
    for top_down in [false, true] {
        let (x, y) = split_long(&HOLD_KEYS, 24);
        let mut bs = seat("b", &y);
        claim_x(&mut bs, &x, 10);
        let mut run = x.blocks[2..].to_vec();
        if top_down {
            run.reverse();
        }
        let last = run.pop().expect("last");
        bs.chain.stash_work.set(Some(8 * run.len() * run.len()));
        let pairs: Vec<ChainBlock> = run.iter().flat_map(|b| [b.clone(), attested_otherwise(b, 0)]).collect();
        let seq = serves(&mut bs, "a", 20, &pairs);
        serves(&mut bs, "a", seq, [&last]);
        assert_eq!(tip(&bs), (24, id_of(&x, x.blocks.last().expect("tip"))), "{top_down}");
    }
}

/// Of two attestations of one block the fuller is taken: a cut may need
/// more signatures than m.
#[test]
fn the_fuller_attestation_of_a_block_is_taken() {
    for order in [[0, 1, 2], [1, 0, 2], [1, 2, 0]] {
        let (x, y) = split_long(&HOLD_KEYS, 4);
        let mut bs = seat("b", &y);
        claim_x(&mut bs, &x, 10);
        let mut below = x.clone();
        below.blocks.truncate(3);
        below.head_hash = id_of(&x, &x.blocks[2]);
        let full = below.seal(3, x.blocks[3].change.clone(), &FIVE);
        let rival = below.seal(3, note(900), &["b", "c", "d"]);
        let at_three = [full.clone(), attested_otherwise(&x.blocks[3], 0), rival];
        let seq = serves(&mut bs, "a", 20, order.iter().map(|i| &at_three[*i]).chain([&x.blocks[2]]));
        serves(&mut bs, "a", seq, [&x.blocks[4]]);
        assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")), "{order:?}");
        assert_eq!(bs.chain.blocks[3], full, "{order:?}");
    }
}

/// The path is found through both identities: `block-v2` and the hold are
/// enabled inside the run.
#[test]
fn a_run_that_enables_block_v2_is_found() {
    for top_down in [false, true] {
        let (x, y) = split_long(&[], 8);
        let mut bs = seat("b", &y);
        claim_x(&mut bs, &x, 10);
        let mut run = x.blocks[2..].to_vec();
        if top_down {
            run.reverse();
        }
        serves(&mut bs, "a", 20, &run);
        assert_eq!(tip(&bs), (x.blocks.last().expect("tip").height, id_of(&x, x.blocks.last().expect("tip"))), "{top_down}");
    }
}

/// However many attestations of the blocks arrive, the claimed run is
/// complete once each of its blocks came once.
#[test]
fn more_attestations_push_no_claimed_block_out() {
    // under block-v2 they are one block; below it the path keeps its own
    for (features, top_down) in [(&HOLD_KEYS[..], false), (&HOLD_KEYS[..], true), (&[], true)] {
        let (x, y) = split_long(features, 6);
        let mut bs = seat("b", &y);
        claim_x(&mut bs, &x, 10);
        let mut run = x.blocks[2..].to_vec();
        if top_down {
            run.reverse();
        }
        let last = run.pop().expect("last");
        // 300 blocks more; only below block-v2 all of them are kept
        bs.chain.stash_work.set(Some(if features.is_empty() { 400_000 } else { 12_000 }));
        let mut seq = serves(&mut bs, "a", 20, &run);
        // without the keys at first: the two blocks below their enabling
        let some = if features.is_empty() { &run[run.len() - 2..] } else { &run[..] };
        let again: Vec<ChainBlock> = (0..300).map(|n| attested_otherwise(&some[n % some.len()], n)).collect();
        seq = serves(&mut bs, "a", seq, &again);
        serves(&mut bs, "a", seq, [&last]);
        assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")), "{features:?} {top_down}");
    }
}

/// Refusing a run without the lost final block keeps what is stashed of the
/// branch that holds it.
#[test]
fn a_refused_run_takes_no_other_with_it() {
    let (x, y) = split(3);
    let mut own = x.clone();
    own.blocks.truncate(2);
    own.head_hash = id_of(&x, &x.blocks[1]);
    for id in 900..905 {
        own.commit(note(id), &["b", "c", "d"]);
    }
    let mut bs = seat("b", &own);
    let top = x.blocks.last().expect("tip");
    *bs.final_reached.borrow_mut() = Some((top.height, id_of(&x, top)));
    let mut z = y.clone();
    z.commit(note(804), &["a", "b", "c"]);
    let mut seq = 20;
    for (block, rival) in x.blocks[2..5].iter().zip(&z.blocks[2..]) {
        seq = serves(&mut bs, "a", seq, [block]);
        serves(&mut bs, "c", seq, [rival]);
    }
    serves(&mut bs, "c", 40, [&z.blocks[5]]);
    assert_eq!(bs.chain.refusals.back().map(|r| r.rule.as_str()), Some("final"));
    assert_eq!(tip(&bs).1, id_of(&own, own.blocks.last().expect("tip")));
    serves(&mut bs, "a", 40, [top]);
    assert_eq!((tip(&bs), bs.final_height()), ((5, id_of(&x, top)), 5));
}

/// A seat that lost its final block stops below it: another block at that
/// height does not extend the chain, the lost one does.
#[test]
fn a_rival_of_the_lost_final_block_extends_nothing() {
    for served in [true, false] {
        let (x, _) = split(1);
        let top = x.blocks.last().expect("tip");
        let mut z = x.clone();
        z.blocks.pop();
        z.head_hash = top.prev.clone();
        let mut bs = seat("b", &z);
        bs.presence.clock_override = Some(1_000);
        *bs.final_reached.borrow_mut() = Some((top.height, id_of(&x, top)));
        let below = tip(&bs);
        z.commit(note(900), &["a", "c", "d"]);
        z.commit(note(901), &["a", "c", "d"]);
        // drained behind the gap or as the next block
        serves(&mut bs, "c", 10, z.blocks[5..].iter().rev());
        serves(&mut bs, "c", 12, &z.blocks[5..]);
        assert_eq!(tip(&bs), below, "{served}");
        assert_eq!(bs.chain.refusals.back().map(|r| r.rule.as_str()), Some("final"));
        assert_eq!(bs.chain.catchup_from, Some(top.height), "asks for the lost one");
        if served {
            serves(&mut bs, "a", 10, [top]);
            assert_eq!((tip(&bs), bs.final_height()), ((5, id_of(&x, top)), 5));
            continue;
        }
        bs.presence.clock_override = Some(1_000 + 1_199);
        bs.chain_heal_tick();
        serves(&mut bs, "c", 14, &z.blocks[5..]);
        assert_eq!(tip(&bs), below, "still held");
        // nobody holds it any more
        bs.presence.clock_override = Some(1_000 + 1_200);
        bs.chain_heal_tick();
        serves(&mut bs, "c", 16, &z.blocks[5..]);
        assert_eq!(tip(&bs), (6, id_of(&z, z.blocks.last().expect("tip"))));
    }
}

/// X without its tip, the final block `b` lost, and that block.
fn lost_tip(x: &Builder) -> (Builder, ChainBlock, crate::State) {
    let top = x.blocks.last().expect("tip").clone();
    let mut z = x.clone();
    z.blocks.pop();
    z.head_hash = top.prev.clone();
    let mut bs = seat("b", &z);
    bs.presence.clock_override = Some(1_000);
    *bs.final_reached.borrow_mut() = Some((top.height, id_of(x, &top)));
    (z, top, bs)
}

/// What every seat showed below the lost block stays final, while it is
/// missed and once it is given up.
#[test]
fn what_was_final_below_a_lost_block_stays() {
    let (x, _) = split(1);
    let (mut z, top, mut bs) = lost_tip(&x);
    for from in ["a", "c", "d", "e"] {
        shows(&mut bs, from, 10, &z);
    }
    assert_eq!(bs.final_height(), 4);
    let mut other = z.clone();
    other.blocks.pop();
    other.head_hash = z.blocks[4].prev.clone();
    let rival = card_beside(&other, &z.blocks[4], true, &["a", "c", "d"]);
    let next = z.commit(note(900), &["a", "c", "d"]);
    for given_up in [false, true] {
        // the reports show less now
        bs.chain.peer_on_branch.clear();
        serves(&mut bs, "c", if given_up { 30 } else { 20 }, [&rival, &next]);
        assert_eq!(bs.final_height(), 4, "{given_up}");
        assert_eq!(id_of(&z, &bs.chain.blocks[4]), id_of(&z, &z.blocks[4]), "{given_up}");
        assert_eq!(tip(&bs).0, if given_up { 5 } else { 4 });
        bs.presence.clock_override = Some(2_200);
        bs.chain_heal_tick();
        assert_ne!(bs.final_reached.borrow().as_ref().map(|r| r.0), Some(top.height));
    }
}

/// The block this seat stood on when it lost its final one may be of the
/// branch it had left: it is not final, and the claimed branch is taken.
#[test]
fn a_given_up_block_pins_no_other_branch() {
    let (x, y) = split(3);
    let mut bs = seat("b", &y);
    bs.presence.clock_override = Some(1_000);
    let top = x.blocks.last().expect("tip");
    *bs.final_reached.borrow_mut() = Some((top.height, id_of(&x, top)));
    let mut y = y;
    let next = y.commit(note(900), &["a", "b", "c"]);
    serves(&mut bs, "c", 10, [&next]);
    bs.presence.clock_override = Some(2_200);
    bs.chain_heal_tick();
    assert_eq!((tip(&bs).0, bs.final_height()), (4, 0));
    claim_x(&mut bs, &x, 20);
    serves(&mut bs, "a", 30, &x.blocks[2..]);
    assert_eq!(tip(&bs), (5, id_of(&x, top)));
}

/// A block below the threshold starts no clock.
#[test]
fn an_unsigned_rival_gives_no_lost_block_up() {
    let (x, _) = split(1);
    let (mut z, top, mut bs) = lost_tip(&x);
    let next = z.commit(note(900), &["a", "c", "d"]);
    let mut unsigned = next.clone();
    unsigned.sigs.truncate(2);
    serves(&mut bs, "c", 10, [&unsigned]);
    assert_eq!((tip(&bs).0, bs.chain.lost_final_since), (4, 0), "refused");
    bs.presence.clock_override = Some(2_200);
    bs.chain_heal_tick();
    serves(&mut bs, "c", 11, [&next]);
    assert_eq!((tip(&bs).0, bs.chain.lost_final_since), (4, 2_200), "from now on");
    serves(&mut bs, "a", 10, [&top]);
    assert_eq!(tip(&bs), (5, id_of(&x, &top)));
}

/// However many attestations of held blocks arrive, a waiting run asks once
/// in a retry interval.
#[test]
fn a_waiting_run_asks_once_in_a_while() {
    let (x, y) = split_long(&[], 8);
    let mut bs = seat("b", &y);
    bs.presence.clock_override = Some(1_000);
    claim_x(&mut bs, &x, 10);
    let mut seq = 20;
    let asked = bs.chain.requests_sent;
    for n in 0..20 {
        seq = serves(&mut bs, "c", seq, [&attested_otherwise(&x.blocks[1], n), &x.blocks[6]]);
    }
    let first = bs.chain.requests_sent - asked;
    assert!((1..=3).contains(&first), "{first}");
    bs.presence.clock_override = Some(1_060);
    seq = serves(&mut bs, "c", seq, [&attested_otherwise(&x.blocks[1], 20)]);
    assert_eq!(bs.chain.requests_sent - asked, first + 1, "and again later");
    serves(&mut bs, "a", seq, &x.blocks[1..]);
    assert_eq!(tip(&bs).1, id_of(&x, x.blocks.last().expect("tip")));
}
