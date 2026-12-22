// SPDX-License-Identifier: GPL-3.0-or-later

//! The final hold against one hostile seat in random order: what is final
//! stays, and the honest run always brings the seat to its head.

use std::collections::BTreeMap;

use molt_core::chain::{BLOCK_V2_FEATURE, FINAL_HOLD_FEATURE, RANK_FEATURE};
use molt_core::{HeightHash, RosterAttestation, WorkspaceEvent};
use rand_chacha::rand_core::{RngCore as _, SeedableRng as _};
use rand_chacha::ChaCha20Rng;

use super::rank_tests::{id_of, note, seat, tip};
use super::test_support::*;
use super::*;

const FIVE: [&str; 5] = ["a", "b", "c", "d", "e"];
const HONEST: [&str; 3] = ["a", "c", "e"];
const FRAMES: usize = 80;

fn below(rng: &mut ChaCha20Rng, n: usize) -> usize {
    usize::try_from(rng.next_u32()).expect("small") % n
}

/// Three of the five seats.
fn signers(rng: &mut ChaCha20Rng) -> Vec<&'static str> {
    let mut all = FIVE.to_vec();
    while all.len() > 3 {
        all.remove(below(rng, all.len()));
    }
    all
}

/// `full` (signed by all) with other signers, in another order, with a
/// signature that counts for nobody.
fn variant(rng: &mut ChaCha20Rng, full: &ChainBlock) -> ChainBlock {
    let mut b = full.clone();
    while b.sigs.len() > 3 && below(rng, 2) == 0 {
        b.sigs.remove(below(rng, b.sigs.len()));
    }
    if below(rng, 2) == 0 {
        b.sigs.push(RosterAttestation { member: format!("zz{}", below(rng, 3)), sig: "00".into() });
    }
    for i in (1..b.sigs.len()).rev() {
        b.sigs.swap(i, below(rng, i + 1));
    }
    b
}

/// `b` grown by `len` cards: the blocks as sealed, and each signed by all.
fn grow(rng: &mut ChaCha20Rng, b: &mut Builder, len: usize, id: u64, fulls: &mut Vec<ChainBlock>) {
    for n in 0..len {
        let change = note(id + u64::try_from(n).expect("small"));
        fulls.push(b.seal(b.blocks.last().expect("tip").height + 1, change.clone(), &FIVE));
        let by = signers(rng);
        b.commit(change, &by);
    }
}

fn run(seed: u8, keys_later: bool) {
    let mut rng = ChaCha20Rng::from_seed([seed; 32]);
    let keys = [BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE];
    let mut x = Builder::new_with_features(&FIVE, 3, if keys_later { &[] } else { &keys }, false);
    let mut fulls = Vec::new();
    grow(&mut rng, &mut x, 2, 1, &mut fulls);
    if keys_later {
        x.commit_org(90, "set_features", &keys.join(" "), &["a", "c", "e"]);
    }
    grow(&mut rng, &mut x, 9, 100, &mut fulls);
    let held = x.blocks.len() - 8;
    // what the honest seats left behind: branches that lost
    let mut rivals = Vec::new();
    for n in 0..3 {
        let mut z = x.clone();
        z.blocks.truncate(held - 1 + below(&mut rng, 6));
        z.head_hash = x.blocks[z.blocks.len()].prev.clone();
        let len = 1 + below(&mut rng, 4);
        grow(&mut rng, &mut z, len, 1_000 * (n + 1), &mut fulls);
        rivals.push(z);
    }
    let mut start = x.clone();
    start.blocks.truncate(held);
    let mut bs = seat("b", &start);
    let mut seqs: BTreeMap<&str, u64> = BTreeMap::new();
    let mut send = |bs: &mut crate::State, from: &'static str, body: WorkspaceEvent| {
        let seq = seqs.entry(from).or_insert(10);
        wire(bs, from, *seq, body);
        *seq += 1;
    };
    let claim = |b: &Builder, block: &ChainBlock| {
        let at = HeightHash { height: block.height, hash: id_of(b, block) };
        WorkspaceEvent::ChainRequest {
            from_height: block.height + 2,
            known: vec![at.clone()],
            turn: None,
            held_final: Some(at),
            final_by_link: false,
        }
    };
    let mut finals: BTreeMap<u64, String> = BTreeMap::new();
    for frame in 0..FRAMES + 2 * x.blocks.len() + 3 {
        let ending = frame.checked_sub(FRAMES);
        match ending {
            Some(n) if n < 3 => send(&mut bs, HONEST[n], claim(&x, x.blocks.last().expect("tip"))),
            Some(n) => send(&mut bs, "a", WorkspaceEvent::Committed(x.blocks[(n - 3) % x.blocks.len()].clone())),
            None => match below(&mut rng, 8) {
                0 | 1 => {
                    let block = x.blocks[held - 1 + below(&mut rng, x.blocks.len() - held + 1)].clone();
                    send(&mut bs, HONEST[below(&mut rng, 3)], WorkspaceEvent::Committed(block));
                }
                2 => {
                    let block = &x.blocks[held - 1 + below(&mut rng, x.blocks.len() - held + 1)];
                    send(&mut bs, HONEST[below(&mut rng, 3)], claim(&x, block));
                }
                3 => {
                    let z = &rivals[below(&mut rng, 3)];
                    send(&mut bs, "d", claim(z, z.blocks.last().expect("tip")));
                }
                4 => {
                    let block = x.blocks[1 + below(&mut rng, x.blocks.len() - 1)].clone();
                    send(&mut bs, "d", WorkspaceEvent::Committed(block));
                }
                _ => {
                    let full = &fulls[below(&mut rng, fulls.len())];
                    let block = variant(&mut rng, full);
                    send(&mut bs, "d", WorkspaceEvent::Committed(block));
                }
            },
        }
        let ids: BTreeMap<u64, String> = bs.chain.blocks.iter().map(|b| (b.height, bs.block_id_of(b))).collect();
        for (height, id) in &finals {
            assert_eq!(ids.get(height), Some(id), "{seed} {keys_later} {frame}: final block {height} replaced");
        }
        if bs.hold_on() {
            finals.extend(ids.range(..=bs.final_height()).map(|(h, id)| (*h, id.clone())));
        }
        for (height, id) in &ids {
            assert!(!bs.chain.final_refused.contains(id), "{seed} {keys_later} {frame}: held block {height} refused");
        }
        let stashed = bs.chain.fork_spares.len() + bs.chain.fork_candidates.len() + bs.chain.pending_blocks.len();
        assert!(stashed <= fulls.len() * 3, "{seed} {keys_later} {frame}: {stashed} stashed");
    }
    assert_eq!(tip(&bs), tip_of(&x), "{seed} {keys_later}: not on the honest head");
}

fn tip_of(b: &Builder) -> (u64, String) {
    let top = b.blocks.last().expect("tip");
    (top.height, id_of(b, top))
}

/// Two tests for each kind of chain, for they run side by side.
#[test]
fn a_hostile_seat_in_random_order_moves_nothing_final() {
    (0..5).for_each(|seed| run(seed, false));
}

#[test]
fn a_hostile_seat_in_random_order_moves_nothing_final_again() {
    (5..10).for_each(|seed| run(seed, false));
}

/// Below `block-v2` every attestation has its own id.
#[test]
fn a_hostile_seat_in_random_order_across_the_activation() {
    (0..5).for_each(|seed| run(seed, true));
}

#[test]
fn a_hostile_seat_in_random_order_across_the_activation_again() {
    (5..10).for_each(|seed| run(seed, true));
}

#[test]
#[ignore = "minutes: the same with more seeds"]
fn a_hostile_seat_in_random_order_many_times() {
    std::thread::scope(|s| {
        for part in 0..4u8 {
            s.spawn(move || {
                for seed in (part..100).step_by(4) {
                    run(seed, false);
                    run(seed, true);
                }
            });
        }
    });
}
