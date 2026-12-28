// SPDX-License-Identifier: GPL-3.0-or-later

//! Seats of one republic make a key in memory: frames get lost, doubled and
//! mixed up, seats go away, crash at every write and lose their disk.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use molt_core::diplomacy::DaoKeySet;
use molt_core::Surface;
use molt_daokey::dkg::{Dealing, Round1, Run, Stage};
use molt_daokey::rand_core::{RngCore, SeedableRng};
use molt_net::dip_frames::{DipFrame, KeyBeat, KeyStart, CLOSED_MAX};
use molt_storage::{dao_step_digest, DaoKeys, DaoSlot, DaoStage};
use rand_chacha::ChaCha20Rng;
use serde_json::{json, Value};
use sha2::Digest;
use zeroize::Zeroizing;

use super::keyrun::*;
use crate::chain::test_support::{chain_peer, Builder};

/// The shares of a finished run, without a machine.
pub(super) fn deal(t: u16, n: u16, rng: &mut ChaCha20Rng) -> Vec<molt_daokey::KeyShare> {
    let sign = |_: &[u8]| [0; 64];
    let run = Run::new([1; 32], 1, 1, [2; 32], t, n, [3; 32]).expect("a run");
    let all = 1..=n;
    let first: Vec<_> =
        all.clone().map(|s| Dealing::start(run.clone(), s, rng, sign).expect("deals").stored()).collect();
    let round1: BTreeMap<u16, Round1> = all
        .clone()
        .zip(&first)
        .map(|(s, d)| (s, Round1::check(&run, s, &d.round1(), &|_, _, _| true).expect("good")))
        .collect();
    let but = |s: u16| round1.iter().filter(|(k, _)| **k != s).map(|(k, v)| (*k, v.clone())).collect();
    let fixed: Vec<_> = first
        .into_iter()
        .map(|d| {
            let others = but(d.seat());
            d.fix(&others).map_err(|e| e.error).expect("fixes").stored()
        })
        .collect();
    let sent: BTreeMap<u16, _> = fixed.iter().map(|f| (f.seat(), f.round2().expect("seals"))).collect();
    let hold = |f: molt_daokey::dkg::Fixed| {
        let me = f.seat();
        let mine = sent.iter().filter(|(s, _)| **s != me);
        let got = mine.map(|(s, all)| (*s, f.check_round2(*s, &all[&me]).expect("good"))).collect();
        f.hold(&got).map_err(|e| e.error).expect("holds").stored().finish().stored()
    };
    fixed.into_iter().map(hold).collect()
}

mod review;

const NAMES: [&str; 9] = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
const VOTE: Vote = Vote { init: 2, gen: 1 };

fn republic(n: usize, m: u8) -> Builder {
    let mut b = Builder::new_with_features(&NAMES[..n], m, &[molt_core::chain::BLOCK_V2_FEATURE], false);
    let who: Vec<&str> = NAMES[..usize::from(m)].to_vec();
    b.commit_org(1, "set_features", molt_core::diplomacy::DIPLOMACY_FEATURE, &who);
    b.commit(applied(2, json!({ "op": "key_init", "gen": 1, "reason": "first" })), &who);
    b
}

fn applied(id: u64, payload: Value) -> molt_core::ChainChange {
    molt_core::ChainChange::Applied { proposal_id: id, surface: Surface::Diplomacy, payload }
}

/// The store's rules, in memory.
#[derive(Clone, Default)]
struct Disk {
    slots: BTreeMap<Hash, DaoSlot>,
    ended: Vec<(Hash, u32)>,
    lost: bool,
    /// The newest final generation, and that at the last loss.
    floor: u32,
    silent: u32,
    /// `lost` ends above it.
    lost_to: u32,
    /// The mark does not confirm the file, until that is settled.
    unconfirmed: bool,
}

impl Disk {
    fn load(&self) -> DaoKeys {
        DaoKeys {
            slots: self.slots.values().cloned().collect(),
            ended: self.ended.clone(),
            pins: Vec::new(),
            silent: self.silent,
            floor: self.floor,
            lost_to: self.lost_to,
            loss: None,
            lost: self.lost,
            confirmed: !self.unconfirmed,
        }
    }

    fn end(&mut self, gone: impl Fn(&DaoSlot) -> bool) {
        self.ended.extend(self.slots.values().filter(|s| gone(s)).map(|s| (s.run, s.generation)));
        self.slots.retain(|_, s| !gone(s));
    }

    fn digest(&self, run: &Hash) -> Option<Hash> {
        self.slots.get(run).map(|s| dao_step_digest(&s.bytes))
    }

    fn has_ended(&self, run: &Hash) -> bool {
        self.ended.iter().any(|(r, _)| r == run)
    }

    /// The step a frame of `run` needs: 1 to 3.
    fn step(&self, run: &Hash) -> u8 {
        match self.slots.get(run).map(|s| stage_of(&s.bytes)) {
            Some(Some(Stage::Dealing(_))) => 1,
            Some(Some(Stage::Fixed(_))) => 2,
            Some(Some(Stage::Held(_))) => 3,
            _ => 0,
        }
    }
}

#[derive(Default)]
struct Node {
    machine: Option<KeyRuns>,
    disk: Disk,
    inbox: VecDeque<(u16, Vec<u8>)>,
    /// Not carried out yet: the store was busy.
    todo: VecDeque<Out>,
    /// Round-1 frames this seat ever sent, by run.
    said: BTreeMap<Hash, BTreeSet<Vec<u8>>>,
    records: Vec<DaoKeySet>,
    shares: BTreeMap<u32, molt_daokey::KeyShare>,
    notes: Vec<Note>,
    /// Transcripts this seat ever dealt under, by run.
    dealt: BTreeMap<Hash, BTreeSet<Vec<u8>>>,
    writes: u32,
    /// Percent busy at this seat alone.
    busy: u32,
    /// Power goes at this write: before it, or after it and before anyone is told.
    crash: Option<(u32, bool)>,
    /// This write reports a failure, and whether it is on the disk anyway.
    fail: Option<(u32, bool)>,
}

struct World {
    b: Builder,
    chain: crate::State,
    nodes: Vec<Node>,
    now: u64,
    rng: ChaCha20Rng,
    /// Percent of frames lost, and doubled.
    loss: u32,
    double: u32,
    /// Percent of store calls that find the store busy.
    busy: u32,
    /// Frames wait for a seat that is away.
    mailbox: bool,
    /// No relay until then.
    heard: Option<u64>,
}

impl World {
    fn new(n: usize, m: u8, seed: u8) -> Self {
        let b = republic(n, m);
        let chain = chain_peer("a", &b, b.blocks.clone());
        let nodes = (0..n).map(|_| Node::default()).collect();
        let mut w = Self { b, chain, nodes, now: 1_000, rng: ChaCha20Rng::from_seed([seed; 32]), loss: 0, double: 0, busy: 0, mailbox: false, heard: Some(0) };
        (1..=n).for_each(|s| w.open(s, Past::default()));
        // up long enough to have heard what the others know
        w.now += 300;
        (1..=n).for_each(|s| w.voted(s));
        w
    }

    fn with<R>(&mut self, seat: usize, f: impl FnOnce(&mut KeyRuns, &Env<'_>) -> R) -> Option<R> {
        let mut machine = self.nodes[seat - 1].machine.take()?;
        let sk = self.b.keys[seat - 1].1.clone();
        let table: Vec<String> = self.b.keys.iter().map(|(m, _)| self.b.pk(m)).collect();
        let random = std::cell::RefCell::new(&mut self.rng);
        let records = &self.nodes;
        let env = Env {
            now: self.now,
            heard: Heard { since: self.heard, secs: self.heard.map_or(0, |at| self.now - at) },
            run: &|vote, nonce| self.chain.diplomacy_run(vote.init, vote.gen, nonce),
            sign: &|m| hex::decode(molt_storage::identity_sign(&sk, m)).expect("hex").try_into().expect("64 bytes"),
            verify: &|seat, m, sig| {
                let pk = table.get(usize::from(seat).wrapping_sub(1));
                pk.is_some_and(|pk| molt_storage::identity_verify(pk, m, &hex::encode(sig)))
            },
            random: &|| {
                let mut out = Zeroizing::new([0; 32]);
                random.borrow_mut().fill_bytes(out.as_mut());
                Some(out)
            },
            carded: &|nonce| {
                let hex = hex::encode(nonce);
                records.iter().any(|n| n.records.iter().any(|r| r.run == hex))
            },
        };
        let out = f(&mut machine, &env);
        self.nodes[seat - 1].machine = Some(machine);
        Some(out)
    }

    fn boot(&mut self, seat: usize, past: Past) {
        self.open(seat, past);
        self.voted(seat);
    }

    fn voted(&mut self, seat: usize) {
        let outs = self.with(seat, |k, env| k.vote(Some(VOTE), env));
        self.carry(seat, outs.unwrap_or_default());
    }

    fn open(&mut self, seat: usize, past: Past) {
        self.nodes[seat - 1].todo.clear();
        let disk = &mut self.nodes[seat - 1].disk;
        let mut keys = disk.load();
        if std::mem::take(&mut disk.unconfirmed) {
            disk.end(|s| s.stage == DaoStage::Dealing);
            disk.lost = true;
            disk.floor = disk.floor.max(past.current.map_or(0, |(gen, _)| gen));
            (disk.silent, disk.lost_to) = (disk.floor, disk.floor);
            (keys.floor, keys.silent, keys.lost_to) = (disk.floor, disk.floor, disk.floor);
        }
        let (me, n) = (u16::try_from(seat).expect("small"), u16::try_from(self.nodes.len()).expect("small"));
        self.nodes[seat - 1].machine = Some(KeyRuns::new(me, n));
        let outs = self.with(seat, |k, env| k.open(keys, past, env)).expect("up");
        self.carry(seat, outs);
    }

    fn down(&mut self, seat: usize) {
        self.nodes[seat - 1].todo.clear();
        self.nodes[seat - 1].machine = None;
    }

    fn up(&self, seat: usize) -> bool {
        self.nodes[seat - 1].machine.is_some()
    }

    fn carry(&mut self, seat: usize, outs: Vec<Out>) {
        self.nodes[seat - 1].todo.extend(outs);
        while !self.nodes[seat - 1].todo.is_empty() {
            let stores = matches!(self.nodes[seat - 1].todo[0], Out::Store { .. } | Out::Finish { .. } | Out::End { .. });
            if stores && self.chance(self.busy.max(self.nodes[seat - 1].busy)) {
                return;
            }
            let Some(out) = self.nodes[seat - 1].todo.pop_front() else { return };
            let node = &mut self.nodes[seat - 1];
            let written = match out {
                Out::Send(frame) => {
                    self.sent(seat, &frame);
                    continue;
                }
                Out::Propose(record) => {
                    node.records.push(record);
                    continue;
                }
                Out::Key { gen, share, .. } => {
                    node.shares.insert(gen, *share);
                    continue;
                }
                Out::Note(note) => {
                    node.notes.push(note);
                    continue;
                }
                Out::End { run, given_up } => {
                    if let Some(slot) = node.disk.slots.get(&run).filter(|s| s.is_final) {
                        let newer = |s: &DaoSlot| s.is_final && s.generation > slot.generation;
                        assert!(given_up || node.disk.slots.values().any(newer), "the store refuses");
                    }
                    node.disk.end(|s| s.run == run);
                    continue;
                }
                Out::Store { op, run, gen, over, stage, bytes } => {
                    assert!(!node.disk.has_ended(&run), "an ended run starts again");
                    assert_eq!(over, node.disk.digest(&run), "another step is held");
                    assert!(over.is_some() || gen > node.disk.floor, "a key of this generation is final");
                    (op, DaoSlot { run, generation: gen, is_final: false, stage, bytes: bytes.into() })
                }
                Out::Finish { op, run, over, bytes } => {
                    assert_eq!(over, node.disk.digest(&run), "another step is held");
                    let DaoSlot { generation, stage, .. } = *node.disk.slots.get(&run).expect("held");
                    assert!(matches!(stage, DaoStage::Held(_)));
                    (op, DaoSlot { run, generation, is_final: true, stage, bytes: bytes.into() })
                }
            };
            node.writes += 1;
            let crash = node.crash.filter(|(at, _)| *at == node.writes);
            let failed = node.fail.filter(|(at, _)| *at == node.writes);
            if !matches!(crash, Some((_, false))) && !matches!(failed, Some((_, false))) {
                let slot = written.1;
                if slot.is_final {
                    node.disk.end(|s| !s.is_final && s.run != slot.run && s.generation <= slot.generation);
                    node.disk.lost &= slot.generation <= node.disk.lost_to;
                    node.disk.floor = node.disk.floor.max(slot.generation);
                }
                node.disk.slots.insert(slot.run, slot);
                assert!(node.disk.slots.len() <= 8, "the store is full");
            }
            // the driver opens the store anew after a failed write
            if crash.or(failed).is_some() {
                self.down(seat);
                return;
            }
            let more = self.with(seat, |k, env| k.stored(written.0, env)).unwrap_or_default();
            self.nodes[seat - 1].todo.extend(more);
        }
    }

    /// A frame leaves only over its step on disk.
    fn sent(&mut self, seat: usize, frame: &DipFrame) {
        let node = &mut self.nodes[seat - 1];
        let (run, step) = match frame {
            DipFrame::Round1(run, bytes) => {
                node.said.entry(*run).or_default().insert(bytes.clone());
                (*run, 1)
            }
            DipFrame::Round2(run, seals) => {
                let one = seals.values().next().expect("a seal");
                node.dealt.entry(*run).or_default().insert(one[one.len() - 84 - 2 - 32..one.len() - 86].to_vec());
                (*run, 2)
            }
            DipFrame::Attest(run, _) => (*run, 3),
            _ => ([0; 32], 0),
        };
        assert!(node.disk.step(&run) >= step, "seat {seat}: step {step} left before it was stored");
        let bytes = frame.to_frame().expect("within bounds");
        for to in (1..=self.nodes.len()).filter(|to| *to != seat) {
            let times = if self.chance(self.loss) { 0 } else { 1 + u32::from(self.chance(self.double)) };
            // no machine: the seat is away and hears nothing
            let times = if self.up(to) || self.mailbox { times } else { 0 };
            for _ in 0..times {
                self.nodes[to - 1].inbox.push_back((u16::try_from(seat).expect("small"), bytes.clone()));
            }
        }
    }

    fn chance(&mut self, percent: u32) -> bool {
        percent > 0 && self.rng.next_u32() % 100 < percent
    }

    fn hear(&mut self, seat: usize, from: usize, frame: &DipFrame) {
        let from = u16::try_from(from).expect("small");
        let outs = self.with(seat, |k, env| k.frame(from, frame.clone(), env)).unwrap_or_default();
        self.carry(seat, outs);
    }

    fn deliver_to(&mut self, seat: usize) {
        while let Some((from, bytes)) = self.nodes[seat - 1].inbox.pop_front() {
            self.hear(seat, from.into(), &DipFrame::from_frame(&bytes).expect("a frame"));
        }
    }

    /// Delivers all there is, in any order when frames get lost.
    fn settle(&mut self) {
        for _ in 0..20_000 {
            let hears = |s: &usize| !self.nodes[s - 1].inbox.is_empty() && (self.up(*s) || !self.mailbox);
            let waiting: Vec<usize> = (1..=self.nodes.len()).filter(hears).collect();
            if waiting.is_empty() {
                return;
            }
            let seat = waiting[usize::try_from(self.rng.next_u32()).expect("fits") % waiting.len()];
            let inbox = &mut self.nodes[seat - 1].inbox;
            let at = if self.loss > 0 { usize::try_from(self.rng.next_u32()).expect("fits") % inbox.len() } else { 0 };
            let (from, bytes) = inbox.remove(at).expect("one");
            if self.up(seat) {
                self.hear(seat, from.into(), &DipFrame::from_frame(&bytes).expect("a frame"));
            }
        }
        panic!("the seats never fall silent");
    }

    fn pass(&mut self, secs: u64) {
        let until = self.now + secs;
        while self.now < until {
            self.now = until.min(self.now + 30);
            for seat in 1..=self.nodes.len() {
                let outs = self.with(seat, |k, env| k.tick(env)).unwrap_or_default();
                self.carry(seat, outs);
            }
            self.settle();
        }
    }

    fn record(&self) -> Option<DaoKeySet> {
        self.nodes.iter().find_map(|n| n.records.last().cloned())
    }

    /// Runs on until a record is put up; the chain takes it.
    fn finish(&mut self, hours: u64) -> DaoKeySet {
        for _ in 0..hours * 6 {
            self.pass(600);
            if let Some(r) = self.record() {
                let mut payload = serde_json::to_value(&r).expect("json");
                payload["op"] = json!("key_set");
                assert_eq!(self.chain.diplomacy_refusal(&payload), None, "the chain takes the record");
                return r;
            }
        }
        let notes: Vec<_> = self.nodes.iter().map(|n| &n.notes).collect();
        panic!("no key after {hours} h: {notes:?}");
    }

    fn run_of(&self, r: &DaoKeySet) -> Run {
        let nonce = hex::decode(&r.run).expect("hex").try_into().expect("32 bytes");
        self.chain.diplomacy_run(r.init, r.gen, nonce).expect("a run")
    }

    /// The record is final everywhere: every seat has the share of one key.
    fn seal(&mut self, r: &DaoKeySet) {
        let run = self.run_of(r).hash();
        for seat in 1..=self.nodes.len() {
            let outs = self.with(seat, |k, env| k.key_final(r.gen, run, env)).expect("up");
            self.carry(seat, outs);
            let node = &self.nodes[seat - 1];
            let share = node.shares.get(&r.gen).expect("a share");
            assert_eq!((hex::encode(share.group().key()), usize::from(share.seat())), (r.key().to_string(), seat));
            assert!(node.disk.slots.values().all(|s| s.is_final), "no seed is left");
        }
    }

    fn current(&self, seat: usize) -> Option<Hash> {
        self.nodes[seat - 1].machine.as_ref().and_then(KeyRuns::current)
    }

    fn progress(&self, seat: usize) -> Progress {
        self.nodes[seat - 1].machine.as_ref().and_then(KeyRuns::progress).expect("an open vote")
    }

    fn one_transcript_per_run(&self) {
        for (i, node) in self.nodes.iter().enumerate() {
            assert!(node.dealt.values().all(|t| t.len() == 1), "seat {} dealt under two transcripts", i + 1);
            assert!(node.said.values().all(|t| t.len() == 1), "seat {} sent two first rounds", i + 1);
        }
    }
}

/// Each case on its own thread: unoptimized curves are slow.
fn each<T: Send>(cases: impl Iterator<Item = T>, f: impl Fn(T) + Sync) {
    std::thread::scope(|s| {
        for case in cases {
            s.spawn(|| f(case));
        }
    });
}

fn framed(b: &[u8]) -> Vec<u8> {
    [&u32::try_from(b.len()).expect("short").to_le_bytes()[..], b].concat()
}

/// All builds name a run alike, and a later one reads what this one stored.
#[test]
fn the_layouts_are_pinned() {
    let start = KeyStart { starter: 1, salt: [2; 32], fresh: BTreeMap::from([(3, [4; 32])]) };
    let pre = [
        framed(b"molt-dao-dkg-nonce-v1"),
        vec![2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0],
        framed(&[2; 32]),
        vec![1, 0, 0, 0, 3, 0],
        framed(&[4; 32]),
    ];
    assert_eq!(run_nonce(VOTE, &start), <Hash>::from(sha2::Sha256::digest(pre.concat())));

    let seen = sha2::Sha256::digest([framed(b"molt-dao-dkg-seen-v1"), framed(&[7; 9])].concat());
    assert_eq!(seen_hash(&[7; 9]), seen[..16]);

    let mut w = World::new(3, 2, 23);
    w.down(3);
    w.pass(60);
    let start = w.nodes[0].machine.as_ref().and_then(KeyRuns::start).expect("a start");
    let run = w.current(1).expect("a run");
    let slot = &w.nodes[0].disk.slots[&run].bytes;
    let head = [
        framed(b"molt-dao-slot-v1"),
        vec![2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0],
        framed(&start.encode().expect("short")),
    ]
    .concat();
    assert_eq!(slot[..head.len()], head);
    let rest = &slot[head.len()..];
    let len = usize::try_from(u32::from_le_bytes(rest[..4].try_into().expect("four"))).expect("fits");
    assert!(matches!(Stage::decode(&rest[4..4 + len]), Ok(Stage::Dealing(_))));
    let theirs = w.nodes[1].said[&run].first().expect("one").clone();
    assert_eq!(rest[4 + len..], [vec![1, 0, 0, 0, 2, 0], framed(&theirs)].concat());
}

// --- the plain way ----------------------------------------------------------

#[test]
fn a_run_ends_in_a_record_the_chain_takes() {
    let mut w = World::new(4, 3, 1);
    let r = w.finish(1);
    assert_eq!((r.gen, r.init, r.dao.len(), r.attest.len()), (1, 2, 3, 4));
    assert_eq!(w.nodes.iter().map(|n| n.records.len()).sum::<usize>(), 1, "one card, not one per seat");
    w.seal(&r);
    assert!(w.nodes.iter().all(|n| n.notes.is_empty()));
}

#[test]
fn lost_doubled_and_mixed_up_frames_only_cost_time() {
    each(0..4, |seed| {
        let mut w = World::new(4, 2, seed);
        (w.loss, w.double) = (40, 30);
        let r = w.finish(400);
        w.one_transcript_per_run();
        w.seal(&r);
    });
}

/// Two seats at a time are enough, whichever they are.
#[test]
fn seats_finish_a_run_without_ever_all_being_online() {
    let mut w = World::new(4, 3, 3);
    (1..=4).for_each(|s| w.down(s));
    let pairs = [(1, 2), (3, 4), (2, 3), (1, 4), (1, 3), (2, 4)];
    for round in 0..40 {
        let (x, y) = pairs[round % pairs.len()];
        w.boot(x, Past::default());
        w.boot(y, Past::default());
        w.pass(390);
        if w.record().is_some() {
            break;
        }
        w.down(x);
        w.down(y);
    }
    let r = w.record().expect("a record");
    w.one_transcript_per_run();
    for s in (1..=4).filter(|s| !w.up(*s)).collect::<Vec<_>>() {
        w.boot(s, Past::default());
    }
    w.seal(&r);
}

/// Before and after each write of a seat: it goes on where its disk stands
/// and never deals twice.
#[test]
fn a_restart_at_every_stored_step_ends_in_one_key() {
    let mut plain = World::new(3, 2, 4);
    plain.finish(1);
    let writes = plain.nodes[1].writes;
    assert!(writes >= 3, "{writes}");
    each((1..=writes).flat_map(|w| [(w, false), (w, true)]), |(at, after)| {
        let mut w = World::new(3, 2, 4);
        w.down(2);
        w.nodes[1] = Node { crash: Some((at, after)), ..Node::default() };
        w.boot(2, Past::default());
        w.pass(900);
        assert!(!w.up(2), "the crash came: {at} {after}");
        w.boot(2, Past::default());
        let r = w.finish(8);
        w.one_transcript_per_run();
        w.seal(&r);
    });
}

/// Read back at its first step with every seat there, it is told at once that
/// there is no later one, also when its peers answered it a moment ago.
#[test]
fn a_restart_in_the_first_step_holds_nothing_up() {
    let found: Vec<(u32, u64)> = (2..=5)
        .filter_map(|at| {
            let mut w = World::new(3, 2, 4);
            w.down(2);
            w.nodes[1] = Node { crash: Some((at, false)), ..Node::default() };
            w.boot(2, Past::default());
            w.pass(420);
            let run = w.current(1).expect("a run");
            if w.up(2) || w.nodes[1].disk.step(&run) != 1 || w.current(3) != Some(run) {
                return None;
            }
            w.boot(2, Past::default());
            let from = w.now;
            while w.nodes[1].disk.step(&run) == 1 {
                w.pass(30);
            }
            w.one_transcript_per_run();
            Some((at, w.now - from))
        })
        .collect();
    assert!(!found.is_empty() && found.iter().all(|(_, secs)| *secs <= 90), "{found:?}");
}

/// Seat 3 repeats its first round while 2 is still writing. The reply from 2
/// reaches 3 before it knows the vote again, so it still needs a beat.
#[test]
fn a_restart_while_a_peer_is_writing_its_first_step() {
    let mut w = World::new(3, 2, 13);
    w.nodes[1].busy = 100;
    w.settle();
    let run = w.current(1).expect("a run");
    assert_eq!(w.current(2), Some(run));
    assert_eq!(w.nodes[1].disk.step(&run), 0);
    assert_eq!(w.nodes[2].disk.step(&run), 1);
    assert!(w.nodes[2].said.contains_key(&run));

    w.down(3);
    w.open(3, Past::default());
    let out = w.with(3, |k, env| k.tick(env)).expect("up");
    w.carry(3, out);
    w.settle();
    w.nodes[1].busy = 0;
    w.carry(2, vec![]);
    w.deliver_to(3);
    w.voted(3);
    // Let 2 answer on its own before any traffic from 1 can prompt a beat.
    w.deliver_to(2);
    w.now += 30;
    let out = w.with(2, |k, env| k.tick(env)).expect("up");
    w.carry(2, out);
    let answer = w.nodes[2].inbox.iter().any(|(from, bytes)| {
        *from == 2 && matches!(DipFrame::from_frame(bytes), Ok(DipFrame::Beat(_)))
    });
    assert!(answer, "seat 2 owes a beat after the restart");
    assert_eq!(w.nodes[2].disk.step(&run), 1, "still waiting for seat 2's beat");
    w.settle();
    w.pass(60);
    let record = w.record().expect("a record within 90 seconds of reopening");
    assert_eq!(w.run_of(&record).hash(), run);
    w.one_transcript_per_run();
}

/// Until the first write returns, keep one checked frame per peer. It belongs
/// with the stored step if another peer is still missing.
#[test]
fn an_early_first_round_is_kept_once_and_survives_reopening() {
    let mut w = World::new(3, 2, 13);
    w.down(3);
    w.nodes[1].busy = 100;
    w.settle();
    let run = w.current(2).expect("a run");
    let first = w.nodes[0].said[&run].first().expect("one").clone();
    for _ in 0..20 {
        w.hear(2, 1, &DipFrame::Round1(run, first.clone()));
    }
    let mut bad = first;
    *bad.last_mut().expect("signature") ^= 1;
    w.hear(2, 1, &DipFrame::Round1(run, bad));
    assert_eq!(w.with(2, |k, _| k.buffered()), Some(2), "one start and one frame");
    assert_eq!(w.progress(2).joined, [2], "the write is pending");
    w.nodes[1].busy = 0;
    w.carry(2, vec![]);
    assert_eq!(w.nodes[1].disk.step(&run), 1, "seat 3 has not spoken");
    w.down(2);
    w.boot(2, Past::default());
    assert_eq!(w.progress(2).joined, [1, 2]);
}

/// A conflicting first round counts even if the first write has not returned.
#[test]
fn two_first_rounds_while_writing_end_the_run() {
    for still_busy in [true, false] {
        let mut w = World::new(3, 2, 13);
        w.nodes[1].busy = 100;
        w.settle();
        let run = w.current(2).expect("a run");
        assert!(w.nodes[2].said.contains_key(&run));
        assert_eq!(w.nodes[1].disk.step(&run), 0);
        if !still_busy {
            w.nodes[1].busy = 0;
            w.carry(2, vec![]);
        }
        let other = w.with(3, |k, env| {
            let nonce = run_nonce(VOTE, &k.start().expect("a start"));
            let full = (env.run)(VOTE, nonce).expect("a run");
            let mut rng = ChaCha20Rng::from_seed([42; 32]);
            Dealing::start(full, 3, &mut rng, env.sign).expect("deals").stored().round1()
        }).expect("up");
        w.hear(2, 3, &DipFrame::Round1(run, other));
        w.nodes[1].busy = 0;
        w.carry(2, vec![]);
        assert!(w.nodes[1].notes.contains(&Note { run, why: Why::TwoRound1, seats: vec![3] }));
        assert_ne!(w.current(2), Some(run));
    }
}

/// However often a seat says its first round again, so many answers an hour.
#[test]
fn repeated_first_rounds_get_a_bounded_number_of_answers() {
    let mut w = World::new(3, 2, 13);
    w.down(3);
    w.pass(60);
    let run = w.current(1).expect("a run");
    let theirs = w.nodes[1].said[&run].first().expect("one").clone();
    let beat = w.with(2, |k, env| k.tick_beat(env)).expect("up");
    w.down(2);
    let mut answers = 0;
    for _ in 0..100 {
        w.now += 30;
        for frame in [DipFrame::Round1(run, theirs.clone()), beat.clone()] {
            let outs = w.with(1, |k, env| k.frame(2, frame, env)).expect("up");
            answers += outs.iter().filter(|o| matches!(o, Out::Send(DipFrame::Beat(_)))).count();
        }
    }
    assert!((2..=6).contains(&answers), "{answers}");
}

// --- which run --------------------------------------------------------------

/// Whoever is there starts; of two starts the lower position wins.
#[test]
fn everybody_ends_up_in_the_best_run() {
    let mut w = World::new(3, 2, 6);
    (1..=3).for_each(|s| w.nodes[s - 1] = Node::default());
    w.boot(3, Past::default());
    assert_eq!(w.current(3), None, "the first position gets its time");
    w.pass(300);
    let late = w.current(3).expect("nobody else came");
    w.boot(1, Past::default());
    let early = w.current(1).expect("the first starts at once");
    assert_ne!(early, late);
    w.boot(2, Past::default());
    w.pass(420);
    assert_eq!([1, 2, 3].map(|s| w.current(s)), [Some(early); 3]);
    let r = w.finish(2);
    assert_eq!(w.run_of(&r).hash(), early);
    assert!(w.nodes[2].disk.has_ended(&late), "seed and all");
}

/// A seat that attested keeps that share beside a better run, and whichever
/// record becomes final, its share is there.
#[test]
fn both_branches_keep_their_share_until_final() {
    for first_wins in [true, false] {
        let mut w = World::new(3, 2, 7);
        let r1 = w.finish(1);
        let held = w.run_of(&r1).hash();
        for s in 1..=3 {
            w.nodes[s - 1].records.clear();
        }
        // a start that beats it: its position is the first and its nonce lower
        let start = (0..=u8::MAX)
            .map(|i| KeyStart { starter: 1, salt: [i; 32], fresh: BTreeMap::new() })
            .find(|s| run_nonce(VOTE, s) < hex::decode(&r1.run).expect("hex").try_into().expect("32 bytes"))
            .expect("one of 256");
        let beat = KeyBeat { init: 2, gen: 1, challenge: None, closed: BTreeSet::new(), start: Some(start), seen: None };
        w.hear(2, 1, &DipFrame::Beat(beat));
        w.pass(600);
        let r2 = w.record().expect("the better run ends too");
        assert_ne!(r1.run, r2.run);
        for n in &w.nodes {
            assert_eq!((n.disk.slots.len(), n.disk.step(&held)), (2, 3), "both shares");
        }
        w.seal(if first_wins { &r1 } else { &r2 });
        assert!(w.nodes.iter().all(|n| n.disk.slots.len() == 1), "the other is gone");
    }
}

/// A run nobody can finish is given up by all, and a new one takes its place.
#[test]
fn a_given_up_run_is_replaced() {
    let mut w = World::new(3, 2, 8);
    w.down(3);
    w.pass(60);
    let old = w.current(1).expect("a run");
    let two = Progress { gen: 1, joined: vec![1, 2], attested: vec![], failed: None, stuck: false };
    assert_eq!(w.progress(1), two);
    assert_eq!(w.progress(2), two);
    assert_eq!(w.nodes[0].machine.as_ref().map(KeyRuns::missing), Some(vec![3]));
    let outs = w.with(2, |k, env| k.start_over(env)).expect("up");
    w.carry(2, outs);
    w.pass(60);
    let new = w.current(1).expect("a run");
    assert!(new != old && w.current(2) == Some(new));
    // the third never heard of the first run, nor of its end
    w.boot(3, Past::default());
    let r = w.finish(2);
    assert_eq!(w.run_of(&r).hash(), new);
}

/// Closing without end is a refusal to take part: a new vote is needed.
#[test]
fn a_vote_carries_a_bounded_number_of_runs() {
    let mut w = World::new(3, 2, 9);
    w.down(3);
    // the first start has none to close
    for _ in 0..=CLOSED_MAX + 1 {
        let outs = w.with(2, |k, env| k.start_over(env)).expect("up");
        w.carry(2, outs);
        // past the first runs it is one an hour
        w.pass(4_000);
    }
    assert_eq!(w.current(2), None);
    assert!(w.nodes[1].notes.iter().any(|n| n.why == Why::NewVote));
    let p = w.progress(2);
    assert_eq!((p.failed, p.stuck), (Some((Why::NewVote, vec![])), true));
}

/// Two different round-1 frames under one seat's key: the run ends, and the
/// seat is named.
#[test]
fn two_faced_seats_are_named_and_the_run_ends() {
    let mut w = World::new(3, 2, 10);
    w.down(3);
    w.pass(60);
    let run = w.current(1).expect("a run");
    let start = w.nodes[0].machine.as_ref().and_then(KeyRuns::start).expect("a start");
    let full = w.chain.diplomacy_run(2, 1, run_nonce(VOTE, &start)).expect("a run");
    let sk = w.b.keys[2].1.clone();
    for seed in [1, 2] {
        let sign = |m: &[u8]| hex::decode(molt_storage::identity_sign(&sk, m)).expect("hex").try_into().expect("64 bytes");
        let mut rng = ChaCha20Rng::from_seed([seed; 32]);
        let dealt = molt_daokey::dkg::Dealing::start(full.clone(), 3, &mut rng, sign).expect("deals").stored();
        w.hear(1, 3, &DipFrame::Round1(run, dealt.round1()));
    }
    assert!(w.nodes[0].notes.contains(&Note { run, why: Why::TwoRound1, seats: vec![3] }));
    assert_ne!(w.current(1), Some(run));
    w.pass(60);
    let p = w.progress(1);
    assert_eq!((p.failed, p.stuck), (Some((Why::TwoRound1, vec![3])), false), "the next one runs");
    w.one_transcript_per_run();
}

/// A seat follows so many better starts and then stays; a run it stayed in and
/// that is closed still gives way, so all meet again.
#[test]
fn better_starts_displace_a_run_a_bounded_number_of_times() {
    let mut w = World::new(3, 2, 20);
    w.down(3);
    w.pass(60);
    let first = w.nodes[0].machine.as_ref().and_then(KeyRuns::start).expect("a start");
    let mut starts: Vec<KeyStart> =
        (0..=u8::MAX).map(|i| KeyStart { starter: 1, salt: [i; 32], fresh: BTreeMap::new() }).collect();
    starts.retain(|s| run_nonce(VOTE, s) < run_nonce(VOTE, &first));
    starts.sort_by_key(|s| std::cmp::Reverse(run_nonce(VOTE, s)));
    starts.truncate(14);
    assert_eq!(starts.len(), 14);
    let mut runs = BTreeSet::new();
    let beat = |start: KeyStart| {
        DipFrame::Beat(KeyBeat { init: 2, gen: 1, challenge: None, closed: BTreeSet::new(), start: Some(start), seen: None })
    };
    for (i, start) in starts.into_iter().enumerate() {
        // two seats tell them, so no one's quota ends it
        w.hear(1, 2 + i % 2, &beat(start));
        w.now += 400;
        runs.extend(w.current(1));
    }
    assert_eq!(runs.len(), 6);
    assert!(w.nodes[0].notes.iter().any(|n| n.why == Why::TooManyStarts));
    let stayed = w.current(1).expect("a run");
    let outs = w.with(1, |k, env| k.start_over(env)).expect("up");
    w.carry(1, outs);
    assert!(w.current(1).is_some_and(|c| c != stayed));
}

/// The store is busy half the time; the same call again does it.
#[test]
fn a_busy_store_only_costs_time() {
    each(0..3, |seed| {
        let mut w = World::new(3, 2, 30 + seed);
        (w.busy, w.loss) = (50, 10);
        let r = w.finish(100);
        w.one_transcript_per_run();
        w.busy = 0;
        w.seal(&r);
    });
}

// --- after a loss -----------------------------------------------------------

/// A seat whose store is gone takes part only in a run that did not exist
/// before, also when two lose it at once.
#[test]
fn a_seat_without_its_store_waits_for_a_new_nonce() {
    for losers in [vec![2], vec![2, 3], vec![1, 2, 3]] {
        let mut w = World::new(3, 2, 11);
        w.pass(30);
        let old = w.current(1).expect("a run");
        for s in &losers {
            w.nodes[s - 1] = Node { disk: Disk { lost: true, ..Disk::default() }, ..Node::default() };
        }
        // attested or not, nobody finishes the old run with them
        w.nodes.iter_mut().for_each(|n| n.records.clear());
        for s in &losers {
            w.boot(*s, Past::default());
        }
        let r = w.finish(6);
        assert_ne!(w.run_of(&r).hash(), old);
        for s in &losers {
            let n = &w.nodes[s - 1];
            assert!(!n.dealt.contains_key(&old) && !n.said.contains_key(&old), "never in the old run again");
        }
        w.seal(&r);
    }
}

/// Also when the peer that tells of a run knows nothing of this seat in it.
#[test]
fn a_seat_without_its_store_joins_only_over_its_challenge() {
    let mut w = World::new(3, 2, 27);
    (1..=3).for_each(|s| w.down(s));
    w.nodes[1] = Node { disk: Disk { lost: true, ..Disk::default() }, ..Node::default() };
    w.boot(2, Past::default());
    let start = KeyStart { starter: 1, salt: [6; 32], fresh: BTreeMap::new() };
    let run = w.chain.diplomacy_run(2, 1, run_nonce(VOTE, &start)).expect("a run").hash();
    let beat = KeyBeat { init: 2, gen: 1, challenge: None, closed: BTreeSet::new(), start: Some(start), seen: None };
    w.hear(2, 1, &DipFrame::Beat(beat));
    w.pass(900);
    assert!(!w.nodes[1].said.contains_key(&run) && w.current(2) != Some(run));
    let own = w.nodes[1].machine.as_ref().and_then(KeyRuns::start).expect("it starts one itself");
    assert!(own.fresh.contains_key(&2));
}

#[test]
fn only_runs_past_the_transcript_outlive_a_rolled_back_store() {
    let mut w = World::new(3, 2, 12);
    w.down(3);
    w.pass(60);
    let early = w.nodes[0].disk.load();
    assert_eq!(early.slots.len(), 1);
    assert_eq!(runs_to_keep(&early), Vec::<Hash>::new());
    w.boot(3, Past::default());
    w.pass(360);
    let late = w.nodes[0].disk.load();
    assert_eq!(runs_to_keep(&late), vec![late.slots[0].run]);
}

/// The whole disk goes back to before round 2, which nothing on it tells: the
/// peers' rows do, and the seat gives the run up.
#[test]
fn a_seat_that_forgot_a_step_learns_it_from_its_peers() {
    let mut w = World::new(3, 2, 13);
    w.down(3);
    w.pass(60);
    let before = w.nodes[1].disk.clone();
    let run = w.current(2).expect("a run");
    w.boot(3, Past::default());
    w.pass(360);
    assert_eq!(w.nodes[1].dealt.get(&run).map(BTreeSet::len), Some(1), "dealt");
    let dealt = std::mem::take(&mut w.nodes[1].dealt);
    w.nodes.iter_mut().for_each(|n| n.records.clear());
    w.nodes[1] = Node { disk: before, dealt, ..Node::default() };
    w.boot(2, Past::default());
    // the frame it lacks comes before anybody could tell it
    let theirs = w.nodes[2].said[&run].first().expect("one").clone();
    w.hear(2, 3, &DipFrame::Round1(run, theirs));
    assert_eq!(w.nodes[1].disk.step(&run), 1, "it waits before it fixes the run");
    w.pass(600);
    assert!(w.nodes[1].notes.contains(&Note { run, why: Why::Forgotten, seats: vec![] }), "{:?}", w.nodes[1].notes);
    assert_ne!(w.current(2), Some(run));
    let r = w.finish(3);
    assert_ne!(w.run_of(&r).hash(), run);
    w.one_transcript_per_run();
}

/// The disk goes back to before the run existed, and the first peer it hears
/// lacks its old frame: it listens before it deals.
#[test]
fn a_seat_never_sends_a_second_first_round() {
    let mut w = World::new(3, 2, 21);
    w.pass(30);
    let run = w.current(2).expect("a run");
    assert_eq!(w.nodes[1].said[&run].len(), 1);
    let start = w.nodes[0].machine.as_ref().and_then(KeyRuns::start).expect("a start");
    let said = std::mem::take(&mut w.nodes[1].said);
    w.nodes.iter_mut().for_each(|n| n.records.clear());
    w.nodes[1] = Node { said, ..Node::default() };
    w.boot(2, Past::default());
    let beat = KeyBeat { init: 2, gen: 1, challenge: None, closed: BTreeSet::new(), start: Some(start), seen: None };
    w.hear(2, 3, &DipFrame::Beat(beat));
    let r = w.finish(3);
    assert_ne!(w.run_of(&r).hash(), run);
    w.one_transcript_per_run();
}

/// The chain has a key this seat attested and its store is empty: that is a
/// loss, whatever the store says, unless the seat ended that key itself.
#[test]
fn an_empty_store_beside_a_final_key_is_a_loss() {
    let mut w = World::new(3, 2, 22);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    let past = Past { current: Some((0, run)), handover: None };
    let asks = |w: &mut World, disk: Disk| {
        w.nodes[0] = Node { disk, ..Node::default() };
        w.boot(1, past);
        let named = w.nodes[0].notes.contains(&Note { run, why: Why::NoShare, seats: vec![] });
        let frame = w.nodes[1].inbox.back().map(|(_, b)| DipFrame::from_frame(b));
        let Some(Some(DipFrame::Beat(b))) = frame.map(|f| f.ok()) else { panic!("a beat") };
        (named, b.challenge.is_some())
    };
    assert_eq!(asks(&mut w, Disk::default()), (true, true));
    assert_eq!(asks(&mut w, Disk { ended: vec![(run, 1)], ..Disk::default() }), (false, false));
}

/// The key was final before the loss: its kept share comes back, and the store
/// and the seat both stay marked until a newer one.
#[test]
fn an_old_key_does_not_end_a_loss() {
    let mut w = World::new(3, 2, 23);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    let held = w.nodes[0].disk.clone();
    for (floor, marked) in [(1, true), (0, false)] {
        w.nodes[0] = Node { disk: Disk { lost: true, floor, silent: floor, lost_to: floor, ..held.clone() }, ..Node::default() };
        w.boot(1, Past { current: Some((0, run)), handover: None });
        assert!(w.nodes[0].disk.slots[&run].is_final && w.nodes[0].shares.contains_key(&1));
        let Some(Ok(DipFrame::Beat(beat))) = w.nodes[1].inbox.back().map(|(_, b)| DipFrame::from_frame(b)) else { panic!("a beat") };
        assert_eq!((w.nodes[0].disk.lost, beat.challenge.is_some()), (marked, marked));
    }
}

/// The chain shows no key, but the store knows that one was final: a chosen
/// branch dropped it. The vote for it waits, and nothing is asked of the store.
#[test]
fn no_run_starts_at_the_stores_floor() {
    let mut w = World::new(3, 2, 23);
    w.nodes[0] = Node { disk: Disk { floor: 1, ..Disk::default() }, ..Node::default() };
    w.boot(1, Past::default());
    w.pass(3_600);
    assert_eq!((w.current(1), w.nodes[0].writes), (None, 0));
}

/// The store cannot say that its file is the newest: a run before its transcript
/// is given up, and the seat joins none it might have been in.
#[test]
fn an_unconfirmed_store_gives_up_early_runs() {
    let mut w = World::new(3, 2, 24);
    w.down(3);
    w.pass(60);
    let run = w.current(2).expect("a run");
    w.nodes[1].disk.unconfirmed = true;
    w.boot(2, Past::default());
    assert!(w.nodes[1].disk.has_ended(&run));
    assert!(w.nodes[1].notes.iter().any(|n| n.why == Why::Unconfirmed));
    w.boot(3, Past::default());
    let r = w.finish(3);
    assert_ne!(w.run_of(&r).hash(), run);
    w.one_transcript_per_run();
}

/// The chain has a key of this generation: no run of it starts here, whatever
/// the store remembers.
#[test]
fn no_run_starts_at_or_below_a_final_generation() {
    let mut w = World::new(3, 2, 25);
    let r = w.finish(1);
    w.seal(&r);
    let run = w.run_of(&r).hash();
    w.nodes[0] = Node::default();
    w.boot(1, Past { current: Some((1, run)), handover: None });
    w.pass(1_000);
    assert_eq!(w.current(1), None);
    // nor right after it became final
    w.voted(2);
    w.pass(1_000);
    assert_eq!(w.current(2), None);
}

/// The store remembers a bounded number of ended runs, so a seat slows down
/// long before and stops in time.
#[test]
fn runs_of_one_key_slow_down_and_end() {
    let ended = |n: u32| -> Vec<(Hash, u32)> {
        (0..n)
            .map(|i| {
                let mut run = [0xee; 32];
                run[..4].copy_from_slice(&i.to_le_bytes());
                (run, 1)
            })
            .collect()
    };
    let mut w = World::new(3, 2, 26);
    let mut at = |n: u32, secs: u64| {
        w.nodes[0] = Node { disk: Disk { ended: ended(n), ..Disk::default() }, ..Node::default() };
        w.down(2);
        w.down(3);
        w.boot(1, Past::default());
        w.pass(secs);
        (w.current(1).is_some(), w.nodes[0].notes.iter().any(|n| n.why == Why::TooManyRuns))
    };
    assert_eq!(at(31, 60), (true, false));
    assert_eq!(at(32, 3_000), (false, false));
    assert_eq!(at(32, 3_660), (true, false));
    assert_eq!(at(511, 3_660), (true, false));
    assert_eq!(at(512, 20_000), (false, true));
}

/// At open every share and seed of a generation the chain has left behind goes.
#[test]
fn old_generations_end_at_the_start() {
    let mut w = World::new(3, 2, 14);
    let r = w.finish(1);
    w.seal(&r);
    let run = w.run_of(&r).hash();
    let is = |past: Past, kept: bool| {
        let mut w2 = World::new(3, 2, 14);
        w2.nodes[0] = Node { disk: w.nodes[0].disk.clone(), ..Node::default() };
        w2.boot(1, past);
        assert_eq!(w2.nodes[0].disk.slots.contains_key(&run), kept);
        assert_eq!(w2.nodes[0].shares.contains_key(&1), kept);
    };
    is(Past { current: Some((1, run)), handover: None }, true);
    is(Past { current: Some((2, [1; 32])), handover: Some(run) }, true);
    is(Past { current: Some((2, [1; 32])), handover: None }, false);
    // a chain that lags knows no key yet: nothing is thrown away
    let mut w3 = World::new(3, 2, 14);
    w3.nodes[0] = Node { disk: w.nodes[0].disk.clone(), ..Node::default() };
    w3.boot(1, Past::default());
    assert!(w3.nodes[0].disk.slots.contains_key(&run));

    // the key became final while this seat was away: its held step finishes
    let mut late = World::new(3, 2, 15);
    let r = late.finish(1);
    let run = late.run_of(&r).hash();
    let disk = late.nodes[1].disk.clone();
    late.boot(2, Past { current: Some((1, run)), handover: None });
    assert!(late.nodes[1].shares.contains_key(&1));
    assert!(late.nodes[1].disk.slots.values().all(|s| s.is_final));
    // or two keys ago: it still signs the handover
    late.nodes[1] = Node { disk, ..Node::default() };
    late.boot(2, Past { current: Some((2, [1; 32])), handover: Some(run) });
    assert!(late.nodes[1].shares.contains_key(&1));
}

/// While no vote is open, a finished share waits for its key; the rest goes.
#[test]
fn an_attested_run_outlives_a_closed_vote() {
    let mut w = World::new(3, 2, 18);
    let r = w.finish(1);
    let run = w.run_of(&r).hash();
    let outs = w.with(1, |k, env| k.vote(None, env)).expect("up");
    w.carry(1, outs);
    w.pass(600);
    assert_eq!(w.nodes[0].disk.step(&run), 3);
    w.seal(&r);

    let mut w = World::new(3, 2, 18);
    w.down(3);
    w.pass(60);
    let outs = w.with(1, |k, env| k.vote(None, env)).expect("up");
    w.carry(1, outs);
    assert!(w.nodes[0].disk.slots.is_empty(), "no seed without a vote");
}

/// The chain has a key this seat's disk never got to: it says so and keeps
/// no seed.
#[test]
fn a_final_key_without_its_share_is_named() {
    let mut w = World::new(3, 2, 19);
    w.down(3);
    w.pass(60);
    let run = w.current(1).expect("a run");
    let want = Note { run, why: Why::NoShare, seats: vec![] };
    let disk = w.nodes[0].disk.clone();
    let outs = w.with(1, |k, env| k.key_final(1, run, env)).expect("up");
    w.carry(1, outs);
    assert!(w.nodes[0].notes.contains(&want) && w.nodes[0].disk.slots.is_empty());

    w.nodes[0] = Node { disk, ..Node::default() };
    w.boot(1, Past { current: Some((1, run)), handover: None });
    assert!(w.nodes[0].notes.contains(&want) && w.nodes[0].disk.has_ended(&run));
}

// --- what others send -------------------------------------------------------

/// Whatever a member sends: no panic, no growth, no other run.
#[test]
fn foreign_frames_are_bounded_and_change_nothing() {
    let mut w = World::new(3, 2, 16);
    w.down(3);
    w.pass(60);
    let run = w.current(1).expect("a run");
    let junk = |i: u32| vec![u8::try_from(i % 251).expect("small"); 90];
    for i in 0..2_000_u32 {
        let from = [0, 2, 3, 4, 300][usize::try_from(i).expect("small") % 5];
        for frame in [
            DipFrame::Round1(run, junk(i)),
            DipFrame::Round2(run, BTreeMap::from([(1, junk(i)), (9, junk(i))])),
            DipFrame::Attest(run, junk(i)),
            DipFrame::Round1([7; 32], junk(i)),
            DipFrame::Beat(KeyBeat {
                init: 2,
                gen: 1,
                challenge: Some([8; 32]),
                closed: BTreeSet::new(),
                start: Some(KeyStart { starter: 3, salt: [u8::try_from(i % 256).expect("small"); 32], fresh: BTreeMap::new() }),
                seen: None,
            }),
        ] {
            let outs = w.with(1, |k, env| k.frame(from, frame, env)).expect("up");
            assert!(!outs.iter().any(|o| matches!(o, Out::Store { .. } | Out::End { .. })), "{from}");
        }
    }
    assert_eq!(w.current(1), Some(run));
    let held = w.nodes[0].machine.as_ref().map(KeyRuns::buffered).expect("up");
    assert!(held <= 64 + 2 * 3, "{held} buffered");
    w.boot(3, Past::default());
    let r = w.finish(3);
    assert_eq!(w.run_of(&r).hash(), run);
}

/// The record of the largest republics does not fit one block: such a run is
/// not even started.
#[test]
fn a_record_that_cannot_be_sealed_starts_no_run() {
    let mut w = World::new(3, 2, 17);
    w.nodes[0] = Node::default();
    w.nodes[0].machine = Some(KeyRuns::new(1, 3));
    let outs = w.with(1, |k, env| {
        k.set_fits(false);
        k.vote(Some(VOTE), env)
    });
    assert!(matches!(outs.expect("up").as_slice(), [Out::Note(Note { why: Why::TooLarge, .. })]));
    assert_eq!(w.current(1), None);
    w.pass(600);
    assert_eq!(w.current(1), None);
    let p = w.progress(1);
    assert_eq!((p.joined, p.failed, p.stuck), (vec![], Some((Why::TooLarge, vec![])), true));
}

/// Names at their longest, the threshold at its highest.
#[test]
fn the_largest_republic_whose_record_fits() {
    let largest = |name: usize, t: fn(u16) -> u16, strict: bool| {
        (2..=255_u16)
            .rev()
            .find(|n| {
                let roster: Vec<String> = (0..*n).map(|i| format!("{i:0name$}")).collect();
                record_fits(t(*n), &roster, strict)
            })
            .unwrap_or(0)
    };
    let table: Vec<_> = [8, 64, 120]
        .into_iter()
        .map(|name| [largest(name, |n| n, false), largest(name, |n| n, true), largest(name, |n| n / 2 + 1, false), largest(name, |n| n / 2 + 1, true)])
        .collect();
    println!("LARGEST n [t=n, t=n strict, majority, majority strict] for names of 8, 64, 120: {table:?}");
    assert!(table.iter().flatten().all(|n| *n >= 100), "{table:?}");
}
