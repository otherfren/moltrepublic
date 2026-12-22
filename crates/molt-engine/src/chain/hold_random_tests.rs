// SPDX-License-Identifier: GPL-3.0-or-later

//! The final hold against one hostile seat in random order: what is final
//! stays, and the honest run always brings the seat to its head, also after
//! a crash that lost the final block.

use std::collections::BTreeMap;

use molt_core::chain::{BLOCK_V2_FEATURE, FINAL_HOLD_FEATURE, RANK_FEATURE};
use molt_core::{HeightHash, RosterAttestation, WorkspaceEvent};
use rand_chacha::rand_core::{RngCore as _, SeedableRng as _};
use rand_chacha::ChaCha20Rng;

use super::rank_tests::{card_beside, id_of, note, seat, tip};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The keys from the founding on; the honest seats claim.
    Claims,
    /// The same with the keys enabled later: below, every attestation has
    /// its own id.
    KeysLater,
    /// The honest seats only report; the rivals lose at their height.
    Reports,
}

/// The requests this seat sent since the last look.
fn asked(bs: &mut crate::State) -> Vec<(u64, Vec<HeightHash>)> {
    let sent = std::mem::take(&mut bs.chain.lock.outbox);
    let request = |e: molt_core::EventEnvelope| match e.body {
        WorkspaceEvent::ChainRequest { from_height, known, .. } => Some((from_height, known)),
        _ => None,
    };
    sent.into_iter().filter_map(request).collect()
}

/// The seat restarts with `blocks`; the final block it had reached is named
/// on disk.
fn crash(b: &Builder, old: &crate::State, blocks: usize) -> crate::State {
    let mut start = b.clone();
    start.blocks = old.chain.blocks[..blocks].to_vec();
    let new = seat("b", &start);
    *new.final_reached.borrow_mut() = old.final_reached.borrow().clone();
    new
}

fn run(seed: u8, kind: Kind) {
    let keys_later = kind == Kind::KeysLater;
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
        if kind == Kind::Reports {
            let first = card_beside(&z, &x.blocks[z.blocks.len()], false, &["a", "c", "e"]);
            z.push(first.clone());
            fulls.push(first);
        }
        let len = 1 + below(&mut rng, 4);
        grow(&mut rng, &mut z, len, 1_000 * (n + 1), &mut fulls);
        rivals.push(z);
    }
    let mut start = x.clone();
    start.blocks.truncate(held);
    let mut bs = seat("b", &start);
    let mut now = 1_000_000;
    bs.presence.clock_override = Some(now);
    let ids_of_x: BTreeMap<u64, String> = x.blocks.iter().map(|b| (b.height, id_of(&x, b))).collect();
    let on_request = seed % 2 == 0;
    let mut requests = 0;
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
            held_final: (kind != Kind::Reports || b.head_hash != x.head_hash).then_some(at),
            final_by_link: false,
        }
    };
    let mut finals: BTreeMap<u64, String> = BTreeMap::new();
    let ending_frames = if on_request { 30 } else { 2 * x.blocks.len() + 3 };
    for frame in 0..FRAMES + ending_frames {
        let ending = frame.checked_sub(FRAMES);
        match ending {
            Some(_) if on_request => {
                if tip(&bs) == tip_of(&x) {
                    break;
                }
                if ending == Some(0) {
                    asked(&mut bs);
                }
                now += 61;
                bs.presence.clock_override = Some(now);
                for from in HONEST {
                    send(&mut bs, from, claim(&x, x.blocks.last().expect("tip")));
                }
                bs.chain_heal_tick();
                for (from, known) in asked(&mut bs) {
                    requests += 1;
                    let shared = known.iter().filter(|k| ids_of_x.get(&k.height) == Some(&k.hash)).map(|k| k.height + 1).max();
                    let from = usize::try_from(shared.unwrap_or(from)).expect("small");
                    for block in x.blocks.iter().skip(from) {
                        send(&mut bs, "a", WorkspaceEvent::Committed(block.clone()));
                    }
                }
            }
            Some(n) if n < 3 => send(&mut bs, HONEST[n], claim(&x, x.blocks.last().expect("tip"))),
            Some(n) => send(&mut bs, "a", WorkspaceEvent::Committed(x.blocks[(n - 3) % x.blocks.len()].clone())),
            None => match below(&mut rng, 11) {
                8 => {
                    now += u64::from(rng.next_u32() % 700);
                    bs.presence.clock_override = Some(now);
                    bs.chain_heal_tick();
                }
                9 if below(&mut rng, 3) == 0 => {
                    let left = bs.chain.blocks.len();
                    let kept = (held + below(&mut rng, left.saturating_sub(held) + 1)).min(left);
                    bs = crash(&start, &bs, kept);
                    bs.presence.clock_override = Some(now);
                    finals.clear();
                }
                9 | 10 => {
                    // left behind by whatever forgot to clear it
                    let full = &x.blocks[1 + below(&mut rng, x.blocks.len() - 1)];
                    let twin = if below(&mut rng, 2) == 0 { full.clone() } else { variant(&mut rng, full) };
                    bs.chain.fork_spares.push(twin);
                }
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
            assert_eq!(ids.get(height), Some(id), "{seed} {kind:?} {frame}: final block {height} replaced");
        }
        if bs.hold_on() {
            finals.extend(ids.range(..=bs.final_height()).map(|(h, id)| (*h, id.clone())));
        }
        for (height, id) in &ids {
            assert!(!bs.chain.final_refused.contains(id), "{seed} {kind:?} {frame}: held block {height} refused");
        }
        for r in bs.chain.refusals.iter().filter(|r| r.rule == "final") {
            assert!(!ids_of_x[&r.height].starts_with(&r.hash), "{seed} {kind:?} {frame}: an honest block {} refused", r.height);
        }
        let stashed = bs.chain.fork_spares.len() + bs.chain.fork_candidates.len() + bs.chain.pending_blocks.len();
        assert!(stashed <= fulls.len() * 3 + FRAMES, "{seed} {kind:?} {frame}: {stashed} stashed");
    }
    assert_eq!(tip(&bs), tip_of(&x), "{seed} {kind:?}: not on the honest head");
    assert!(requests <= 20, "{seed} {kind:?}: {requests} requests");
}

fn tip_of(b: &Builder) -> (u64, String) {
    let top = b.blocks.last().expect("tip");
    (top.height, id_of(b, top))
}

fn runs(kind: Kind, seeds: std::ops::Range<u8>) {
    seeds.for_each(|seed| run(seed, kind));
}

#[test]
fn a_hostile_seat_in_random_order_moves_nothing_final() {
    runs(Kind::Claims, 0..8);
}

#[test]
fn a_hostile_seat_in_random_order_across_the_activation() {
    runs(Kind::KeysLater, 0..8);
}

#[test]
fn a_hostile_seat_in_random_order_beside_reports_alone() {
    runs(Kind::Reports, 0..8);
}

#[test]
#[ignore = "minutes: the same with more seeds"]
fn a_hostile_seat_in_random_order_many_times() {
    std::thread::scope(|s| {
        for kind in [Kind::Claims, Kind::KeysLater, Kind::Reports] {
            s.spawn(move || runs(kind, 8..58));
            s.spawn(move || runs(kind, 58..108));
        }
    });
}
