// SPDX-License-Identifier: GPL-3.0-or-later

//! A lagging fallback sealer: since D1 it waits for the turn-holder; a
//! pre-D1 seat (the `clock_fallback` seam) still seals a second block at a
//! height the first in line already sealed - do three seats converge once
//! the frames arrive, in every arrival order?

use super::governance::{FALLBACK_ASK_SECS, SEALER_GRACE_SECS};
use crate::chain::test_support::*;
use molt_core::{EventEnvelope, ProposalId, Surface, WorkspaceEvent};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const T: u64 = 1_751_000_000;
/// The sealing line by name: dora first, petra the fallback, walter last.
const SEATS: [&str; 3] = ["dora", "petra", "walter"];
const A: usize = 0;
const B: usize = 1;
const C: usize = 2;
/// Rounds of 30 s after the lag ends: past every debounce, backoff and TTL.
const SETTLE_ROUNDS: usize = 120;

type Link = (usize, usize);

fn hear(st: &mut crate::State, now: u64) {
    st.presence.clock_override = Some(now);
    st.session.active_workspace = "w-fork".to_string();
    let roster = st.roster();
    let members = molt_core::roster_members(&roster, now, |_| now);
    st.session.workspaces.retain(|w| w.id != "w-fork");
    st.session.workspaces.push(molt_core::WorkspaceInfo {
        id: "w-fork".to_string(),
        name: "Chess Club".to_string(),
        detail: "2-of-3".to_string(),
        synced: false,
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
        net: "nostr".to_string(),
        encrypted: false,
        members,
        agenda: String::new(),
        restored: false,
    });
}

/// A free-signing 2-of-3 seat on a Nostr transport (the pacing and the
/// sealing line are on), its head old enough that the pacing round is over.
fn seat(member: &str, b: &Builder) -> crate::State {
    let mut st = genesis_seat(member, b, b.blocks.clone());
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    hear(&mut st, T);
    st.chain.head_moved_at = T - 100;
    st
}

/// Three seats in one process with a frame queue per directed link.
struct Net {
    seats: Vec<crate::State>,
    now: u64,
    queues: BTreeMap<Link, VecDeque<EventEnvelope>>,
    held: BTreeSet<Link>,
    lossy: BTreeSet<Link>,
    passed: BTreeMap<Link, u64>,
    lost: BTreeMap<Link, Vec<EventEnvelope>>,
}

impl Net {
    fn new(b: &Builder) -> Self {
        Self {
            seats: SEATS.iter().map(|m| seat(m, b)).collect(),
            now: T,
            queues: BTreeMap::new(),
            held: BTreeSet::new(),
            lossy: BTreeSet::new(),
            passed: BTreeMap::new(),
            lost: BTreeMap::new(),
        }
    }

    /// Move every own frame the seats recorded onto their outgoing links.
    fn collect(&mut self) -> bool {
        let mut any = false;
        for from in 0..self.seats.len() {
            for env in std::mem::take(&mut self.seats[from].chain.lock.outbox) {
                any = true;
                for to in (0..self.seats.len()).filter(|to| *to != from) {
                    self.queues.entry((from, to)).or_default().push_back(env.clone());
                }
            }
        }
        any
    }

    fn drain_link(&mut self, link: Link) -> bool {
        let frames: Vec<EventEnvelope> = self.queues.get_mut(&link).map(|q| q.drain(..).collect()).unwrap_or_default();
        let moved = !frames.is_empty();
        for env in frames {
            if self.lossy.contains(&link) {
                let n = self.passed.entry(link).or_insert(0);
                *n += 1;
                if *n % 2 == 0 {
                    self.lost.entry(link).or_default().push(env);
                    continue;
                }
            }
            let by = env.by.clone();
            self.seats[link.1].cmd_net_delivered(by, env, None).expect("a delivery acks");
        }
        moved
    }

    /// Deliver what one link holds now, whether held or not.
    fn flush(&mut self, link: Link) {
        self.collect();
        self.drain_link(link);
    }

    /// Deliver on every open link until nothing moves.
    fn pump(&mut self) {
        for _ in 0..256 {
            self.collect();
            let open: Vec<Link> = self
                .queues
                .iter()
                .filter(|(l, q)| !q.is_empty() && !self.held.contains(l))
                .map(|(l, _)| *l)
                .collect();
            if open.is_empty() {
                return;
            }
            for link in open {
                self.drain_link(link);
            }
        }
        panic!("the frames never settle:\n{}", self.picture());
    }

    /// Every seat's clock to `now` and its delivery tick, no delivery.
    fn tick(&mut self) {
        let now = self.now;
        for s in &mut self.seats {
            hear(s, now);
            s.cmd_net_delivery_tick().expect("tick");
        }
    }

    fn advance(&mut self, secs: u64) {
        self.now += secs;
        self.tick();
        self.pump();
    }

    fn hold(&mut self, links: &[Link]) {
        self.held.extend(links.iter().copied());
    }

    fn release_all(&mut self) {
        self.collect();
        self.held.clear();
    }

    fn reorder(&mut self, link: Link, f: impl FnOnce(&mut Vec<EventEnvelope>)) {
        self.collect();
        let q = self.queues.entry(link).or_default();
        let mut frames: Vec<EventEnvelope> = q.drain(..).collect();
        f(&mut frames);
        q.extend(frames);
    }

    /// The delivery guarantee resends what a lossy link swallowed.
    fn resend_lost(&mut self) {
        self.lossy.clear();
        for (link, frames) in std::mem::take(&mut self.lost) {
            self.queues.entry(link).or_default().extend(frames);
        }
    }

    fn settle(&mut self) {
        for _ in 0..SETTLE_ROUNDS {
            self.advance(30);
        }
    }

    fn picture(&self) -> String {
        let short = |h: &str| h.get(..8).unwrap_or(h).to_string();
        self.seats
            .iter()
            .map(|s| {
                let chain: Vec<String> = s.chain.blocks.iter().map(|b| format!("{}:{}", b.height, short(&s.block_id_of(b)))).collect();
                format!(
                    "{}: head {:?} chain {:?} diverged {:?} candidates {:?} pending {:?} catchup {:?} final {} last_fork {:?}",
                    s.member(),
                    s.chain.head.as_ref().map(|h| (h.height, short(&h.hash))),
                    chain,
                    s.chain.diverged.keys().collect::<Vec<_>>(),
                    s.chain.fork_candidates.keys().collect::<Vec<_>>(),
                    s.chain.pending_blocks.keys().collect::<Vec<_>>(),
                    s.chain.catchup_from,
                    s.final_height(),
                    s.chain.last_fork.as_ref().map(|f| (f.peer.clone(), f.height, f.outcome.clone())),
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn note(st: &mut crate::State, title: &str) -> u64 {
    propose(st, Surface::Memory, json!({ "op": "add_note", "title": title }))
}

fn approve(st: &mut crate::State, id: u64) {
    st.cmd_approve(ProposalId(id), None).expect("approve");
}

fn block_at(st: &crate::State, height: u64) -> Option<String> {
    st.chain.blocks.iter().find(|b| b.height == height).map(|b| st.block_id_of(b))
}

/// Which of petra's links lag after walter's approval reached her.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lag {
    /// Only her inbound: her block reaches the others at once.
    Inbound,
    /// Both ways: dora and walter build on before her block reaches them.
    Both,
}

struct Fork {
    net: Net,
    x: String,
    y: String,
}

/// dora seals X at 1 (signed by dora + walter) while petra's inbound lags,
/// and dora and walter build `above` more blocks. petra holds her own
/// proposal sealable at 1 with walter's position-bound approval. `clock`:
/// petra is a pre-D1 build that seals its fallback on the clock.
fn lagging(k: u32, lag: Lag, above: u64, clock: bool) -> (Net, String) {
    let b = Builder::new_with_features(&SEATS, 2, &["memory", molt_core::chain::BLOCK_V2_FEATURE], false);
    let mut net = Net::new(&b);
    net.seats[B].lock_seams.clock_fallback.store(clock, std::sync::atomic::Ordering::SeqCst);
    net.hold(&[(A, B)]);
    let p2 = note(&mut net.seats[B], &format!("petra {k}"));
    net.pump();
    let p1 = note(&mut net.seats[A], &format!("dora {k}"));
    net.pump();
    approve(&mut net.seats[C], p1);
    approve(&mut net.seats[C], p2);
    net.flush((C, B));
    net.hold(&[(C, B)]);
    if lag == Lag::Both {
        net.hold(&[(B, A), (B, C)]);
    }
    net.pump();
    let x = block_at(&net.seats[A], 1).unwrap_or_else(|| panic!("dora sealed at 1:\n{}", net.picture()));
    assert_eq!(block_at(&net.seats[C], 1).as_ref(), Some(&x), "walter holds dora's block");
    assert_eq!(net.seats[B].chain.blocks.len(), 1, "petra holds the genesis only");
    for i in 0..above {
        net.advance(10);
        let id = note(&mut net.seats[A], &format!("dora {k} {i}"));
        net.pump();
        approve(&mut net.seats[C], id);
        net.pump();
        assert_eq!(net.seats[A].chain.head.as_ref().map(|h| h.height), Some(2 + i), "dora sealed:\n{}", net.picture());
    }
    (net, x)
}

/// [`lagging`] with petra on the pre-D1 clock: she seals Y at 1 as the
/// fallback - the mixed-fleet fork.
fn fork(k: u32, lag: Lag, above: u64) -> Fork {
    let (mut net, x) = lagging(k, lag, above, true);
    while net.seats[B].chain.blocks.len() == 1 {
        assert!(net.now < T + 300, "petra never sealed:\n{}", net.picture());
        net.advance(10);
    }
    let y = block_at(&net.seats[B], 1).expect("petra's block");
    Fork { net, x, y }
}

/// [`fork`] with petra's block below (`lower`) or above dora's.
fn fork_where(lower: bool, lag: Lag, above: u64) -> Fork {
    for k in 0..64 {
        let f = fork(k, lag, above);
        if (f.y < f.x) == lower {
            return f;
        }
    }
    panic!("no title gives the order");
}

fn assert_converged(net: &Net, what: &str) {
    let heads: Vec<(u64, String)> =
        net.seats.iter().map(|s| s.chain.head.as_ref().map(|h| (h.height, h.hash.clone())).expect("a head")).collect();
    assert!(heads.iter().all(|h| *h == heads[0]), "{what}: the seats did not converge:\n{}", net.picture());
    for s in &net.seats {
        assert!(s.chain.diverged.is_empty(), "{what}: {} still marks a divergence:\n{}", s.member(), net.picture());
        assert!(s.final_height() + 1 >= heads[0].0, "{what}: {} final lags the head:\n{}", s.member(), net.picture());
    }
}

/// After a re-base, a block of the dropped branch buffered as a gap must
/// not outlive the head passing it: every "catching up" gate reads the buffer.
#[test]
fn a_reorg_leaves_no_stale_catchup_buffer() {
    let mut f = fork_where(true, Lag::Both, 2);
    f.net.release_all();
    f.net.settle();
    for s in &f.net.seats {
        let head = s.chain.head.as_ref().map_or(0, |h| h.height);
        assert!(
            s.chain.pending_blocks.keys().all(|h| *h > head),
            "{} buffers a block at or below its head:\n{}",
            s.member(),
            f.net.picture()
        );
    }
}

/// D1: dora's answer never reaches petra while her inbound lags, so the
/// fallback never seals; once the frames flow she holds dora's block.
#[test]
fn a_lagging_fallback_waits_for_the_turn_holder() {
    let (mut net, x) = lagging(0, Lag::Both, 0, false);
    while net.now < T + 20 * SEALER_GRACE_SECS {
        net.advance(10);
        assert_eq!(net.seats[B].chain.blocks.len(), 1, "petra sealed at 1:\n{}", net.picture());
    }
    assert_eq!(net.seats[B].chain_sync().seal_waits_on, vec!["dora".to_string()]);
    net.release_all();
    net.settle();
    assert_eq!(block_at(&net.seats[B], 1), Some(x), "petra holds dora's block:\n{}", net.picture());
    assert!(net.seats.iter().all(|s| s.chain.fork_decisions == 0), "no fork was decided:\n{}", net.picture());
    assert_converged(&net, "waited");
}

/// The mixed-fleet guard: a pre-D1 fallback still seals a second block at 1.
#[test]
fn a_clock_fallback_seals_a_second_block_at_the_height() {
    let f = fork(0, Lag::Both, 0);
    assert_ne!(f.x, f.y, "two blocks at one height");
    assert_eq!(block_at(&f.net.seats[A], 1), Some(f.x.clone()));
    assert_eq!(block_at(&f.net.seats[C], 1), Some(f.x));
    assert_eq!(block_at(&f.net.seats[B], 1), Some(f.y));
}

#[test]
fn the_fork_converges_when_the_fallback_block_is_lower() {
    let mut f = fork_where(true, Lag::Inbound, 0);
    f.net.release_all();
    f.net.settle();
    assert_converged(&f.net, "lower");
}

#[test]
fn the_fork_converges_when_the_fallback_block_is_higher() {
    let mut f = fork_where(false, Lag::Inbound, 0);
    f.net.release_all();
    f.net.settle();
    assert_converged(&f.net, "higher");
}

fn above_the_fork(lower: bool) {
    let mut f = fork_where(lower, Lag::Both, 2);
    f.net.release_all();
    f.net.settle();
    assert_converged(&f.net, &format!("above, lower={lower}"));
}

#[test]
fn the_fork_converges_after_two_blocks_above_it_lower() {
    above_the_fork(true);
}

#[test]
fn the_fork_converges_after_two_blocks_above_it_higher() {
    above_the_fork(false);
}

/// petra meets dora's block 2 (unlinked for her) before dora's block 1.
fn child_before_parent(lower: bool) {
    let mut f = fork_where(lower, Lag::Both, 2);
    f.net.reorder((A, B), |frames| {
        frames.sort_by_key(|e| match &e.body {
            WorkspaceEvent::Committed(b) if b.height > 1 => 0,
            _ => 1,
        });
    });
    f.net.release_all();
    f.net.settle();
    assert_converged(&f.net, &format!("child first, lower={lower}"));
}

#[test]
fn the_fork_converges_when_the_child_arrives_first_lower() {
    child_before_parent(true);
}

#[test]
fn the_fork_converges_when_the_child_arrives_first_higher() {
    child_before_parent(false);
}

/// petra's old ask and her block reach dora only after her newer frames.
fn late_and_reversed(lower: bool) {
    let mut f = fork_where(lower, Lag::Both, 2);
    f.net.collect();
    f.net.held = BTreeSet::from([(B, A)]);
    f.net.pump();
    for _ in 0..4 {
        f.net.advance(30);
    }
    f.net.reorder((B, A), |frames| frames.reverse());
    assert!(
        f.net.queues.get(&(B, A)).is_some_and(|q| q.iter().any(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. }))),
        "an old request waits on the link"
    );
    f.net.release_all();
    f.net.settle();
    assert_converged(&f.net, &format!("late and reversed, lower={lower}"));
}

#[test]
fn the_fork_converges_when_old_frames_arrive_last_lower() {
    late_and_reversed(true);
}

#[test]
fn the_fork_converges_when_old_frames_arrive_last_higher() {
    late_and_reversed(false);
}

/// petra -> dora passes every second frame for ten rounds; the delivery
/// guarantee resends the rest afterwards.
fn lossy(lower: bool) {
    let mut f = fork_where(lower, Lag::Both, 2);
    f.net.collect();
    f.net.lossy.insert((B, A));
    f.net.release_all();
    for _ in 0..10 {
        f.net.advance(30);
    }
    f.net.resend_lost();
    f.net.settle();
    assert_converged(&f.net, &format!("lossy, lower={lower}"));
}

#[test]
fn the_fork_converges_over_a_lossy_link_lower() {
    lossy(true);
}

#[test]
fn the_fork_converges_over_a_lossy_link_higher() {
    lossy(false);
}

/// dora's frames before the ask are lost; the ask reaches her and her
/// answer reaches petra inside the ask round: no second block.
#[test]
fn the_fallback_ask_is_answered() {
    let b = Builder::new_with_features(&SEATS, 2, &["memory", molt_core::chain::BLOCK_V2_FEATURE], false);
    let mut net = Net::new(&b);
    net.hold(&[(A, B)]);
    let p2 = note(&mut net.seats[B], "petra");
    net.pump();
    let p1 = note(&mut net.seats[A], "dora");
    net.pump();
    approve(&mut net.seats[C], p1);
    approve(&mut net.seats[C], p2);
    net.flush((C, B));
    net.hold(&[(C, B)]);
    net.pump();
    let x = block_at(&net.seats[A], 1).expect("dora sealed");
    while net.seats[B].chain.turn_wait.as_ref().map(|w| w.target) != Some(1) {
        assert!(net.now < T + SEALER_GRACE_SECS, "petra never asked:\n{}", net.picture());
        net.collect();
        net.queues.remove(&(A, B));
        net.now += 10;
        net.tick();
    }
    net.collect();
    net.queues.remove(&(A, B));
    net.held.remove(&(A, B));
    net.pump();
    assert_eq!(block_at(&net.seats[B], 1), Some(x.clone()), "the answer arrived inside the ask round:\n{}", net.picture());
    let answer = net.seats[B].chain.turn_wait.as_ref().and_then(|w| w.answers.get("dora").cloned());
    assert!(answer.is_some_and(|a| a.top == 1 && !a.sealing), "dora's turn answer names her block:\n{}", net.picture());
    for _ in 0..(FALLBACK_ASK_SECS / 10 + 6) {
        net.advance(10);
    }
    assert_eq!(block_at(&net.seats[B], 1), Some(x), "no second block at 1:\n{}", net.picture());
    assert!(net.seats.iter().all(|s| s.chain.fork_decisions == 0), "no fork was decided:\n{}", net.picture());
}

/// petra asks before dora seals, and dora's frames never reach her: walter's
/// head report is all she hears, and it alone must fetch the block.
#[test]
fn a_seat_that_learns_it_is_behind_asks_without_waiting_for_its_beacon() {
    let b = Builder::new_with_features(&SEATS, 2, &["memory", molt_core::chain::BLOCK_V2_FEATURE], false);
    let mut net = Net::new(&b);
    net.hold(&[(A, B), (C, A)]);
    let p2 = note(&mut net.seats[B], "petra");
    net.pump();
    let p1 = note(&mut net.seats[A], "dora");
    net.pump();
    approve(&mut net.seats[C], p1);
    approve(&mut net.seats[C], p2);
    net.flush((C, B));
    net.hold(&[(C, B)]);
    net.pump();
    while net.seats[B].chain.turn_wait.as_ref().map(|w| w.target) != Some(1) {
        assert!(net.now < T + 2 * SEALER_GRACE_SECS, "petra never asked:\n{}", net.picture());
        net.advance(10);
    }
    assert!(block_at(&net.seats[A], 1).is_none(), "dora sealed before the ask:\n{}", net.picture());
    net.held.remove(&(C, A));
    net.pump();
    let x = block_at(&net.seats[A], 1).unwrap_or_else(|| panic!("dora sealed at 1:\n{}", net.picture()));
    assert_eq!(block_at(&net.seats[C], 1).as_ref(), Some(&x), "walter holds dora's block");
    net.held.remove(&(C, B));
    let from = net.now;
    while block_at(&net.seats[B], 1).is_none() {
        assert!(net.now < from + 60, "petra waits for her beacon:\n{}", net.picture());
        net.advance(10);
    }
    assert_eq!(block_at(&net.seats[B], 1), Some(x), "petra holds dora's block:\n{}", net.picture());
    assert!(net.seats.iter().all(|s| s.chain.fork_decisions == 0), "no fork was decided:\n{}", net.picture());
}

/// A claim nobody serves costs one ask, not one per tick; a diverged
/// seat's claim costs none.
#[test]
fn an_unserved_claim_costs_one_ask_and_a_diverged_one_none() {
    let b = Builder::new_with_features(&SEATS, 2, &["memory", molt_core::chain::BLOCK_V2_FEATURE], false);
    for diverged in [false, true] {
        let mut net = Net::new(&b);
        net.advance(1);
        if diverged {
            let d = molt_core::ChainDivergence { peer: "walter".to_string(), since_height: 1, seen_ts: T };
            net.seats[B].chain.diverged.insert("walter".to_string(), d);
        }
        net.seats[B].note_peer_height("walter", 5);
        let sent = net.seats[B].chain.requests_sent;
        for _ in 0..50 {
            net.advance(1);
        }
        let asks = net.seats[B].chain.requests_sent - sent;
        assert_eq!(asks, u64::from(!diverged), "diverged={diverged}:\n{}", net.picture());
    }
}

/// A block in flight while a peer already reports it costs one ask.
#[test]
fn a_block_in_flight_costs_one_ask() {
    let b = Builder::new_with_features(&SEATS, 2, &["memory", molt_core::chain::BLOCK_V2_FEATURE], false);
    let mut net = Net::new(&b);
    net.advance(1);
    net.hold(&[(A, B)]);
    let p = note(&mut net.seats[A], "dora");
    net.pump();
    approve(&mut net.seats[C], p);
    net.pump();
    let x = block_at(&net.seats[A], 1).unwrap_or_else(|| panic!("dora sealed at 1:\n{}", net.picture()));
    let sent = net.seats[B].chain.requests_sent;
    for _ in 0..20 {
        net.advance(1);
    }
    net.release_all();
    for _ in 0..20 {
        net.advance(1);
    }
    assert_eq!(block_at(&net.seats[B], 1), Some(x), "petra holds dora's block:\n{}", net.picture());
    assert_eq!(net.seats[B].chain.requests_sent - sent, 1, "one ask:\n{}", net.picture());
}
