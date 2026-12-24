// SPDX-License-Identifier: GPL-3.0-or-later

//! Seats of one DAO sign in memory: coordinators vanish or double, seats lag,
//! lie, or fall silent.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use molt_core::diplomacy::Said;
use molt_daokey::rand_core::{RngCore, SeedableRng};
use molt_daokey::{commit, digest, verify, Commitment, KeyShare, Package, SigShare};
use molt_net::dip_frames::{DipFrame, Hash, SignAsk, SignKind};
use rand_chacha::ChaCha20Rng;
use sha2::Digest;
use zeroize::Zeroizing;

use super::sign::*;

mod review;

const GEN: u32 = 1;

fn copy(key: &KeyShare) -> KeyShare {
    KeyShare::decode(&key.encode()).expect("a share")
}

fn what(i: u8) -> Statement {
    Statement { kind: SignKind::Message, reference: [i; 32] }
}

#[derive(Default)]
struct Node {
    signer: Option<Signer>,
    /// What its chain and store let the DAO say.
    knows: BTreeMap<Statement, Vec<u8>>,
    pins: BTreeMap<Statement, Hash>,
    /// The generation of each.
    newest: BTreeMap<Statement, u32>,
    /// Its store was lost.
    silent: bool,
    pin_fails: bool,
    /// Its statements need no pin.
    unpinned: bool,
    inbox: VecDeque<(u16, DipFrame)>,
    signed: Vec<(Statement, Vec<u8>)>,
    faults: Vec<(u16, SignFault)>,
    /// And when that was said.
    late: Vec<(u16, u64)>,
    sent: Vec<DipFrame>,
    /// Sends no shares.
    mute: bool,
    /// When it was last there.
    heard: u64,
}

type Turn<'a> = Box<dyn FnOnce(&mut Signer, &SignEnv<'_>) -> Vec<SignOut> + 'a>;

struct World {
    keys: Vec<KeyShare>,
    nodes: Vec<Node>,
    now: u64,
    rng: ChaCha20Rng,
    loss: u32,
    /// A seat that is gone still counts as heard.
    stale: bool,
}

impl World {
    /// Everybody knows and wants statement 1.
    fn new(t: u16, n: u16, seed: u8) -> Self {
        let mut w = Self::idle(t, n, seed);
        for s in 1..=usize::from(n) {
            w.nodes[s - 1].knows.insert(what(1), b"we agree".to_vec());
        }
        w
    }

    fn idle(t: u16, n: u16, seed: u8) -> Self {
        let mut rng = ChaCha20Rng::from_seed([seed; 32]);
        let keys = super::keyrun_tests::deal(t, n, &mut rng);
        let nodes = (1..=n)
            .map(|s| {
                let mut signer = Signer::new(s, n);
                signer.set_key(GEN, Some(copy(&keys[usize::from(s) - 1])));
                Node { signer: Some(signer), heard: 1_000, ..Node::default() }
            })
            .collect();
        Self { keys, nodes, now: 1_000, rng, loss: 0, stale: false }
    }

    fn with(&mut self, seat: usize, f: impl FnOnce(&mut Signer, &SignEnv<'_>) -> Vec<SignOut>) {
        self.with_dyn(seat, Box::new(f));
    }

    fn with_dyn(&mut self, seat: usize, f: Turn<'_>) {
        let Some(mut signer) = self.nodes[seat - 1].signer.take() else { return };
        let up: Vec<u16> = (1..=self.nodes.len())
            .filter(|s| *s == seat || self.stale || self.nodes[s - 1].signer.is_some())
            .map(|s| u16::try_from(s).expect("small"))
            .collect();
        let heard: Vec<u64> = self.nodes.iter().map(|n| n.heard).collect();
        let random = std::cell::RefCell::new(&mut self.rng);
        let node = &self.nodes[seat - 1];
        let env = SignEnv {
            now: self.now,
            statement: &|s| node.knows.get(s).cloned(),
            pinned: &|s, _| match node.pins.get(s) {
                Some(d) => Pinned::To(*d),
                None if node.silent => Pinned::Unknown,
                None => Pinned::Nothing,
            },
            present: &|_| up.clone(),
            silence: &|s| self.now.saturating_sub(heard[usize::from(s) - 1]),
            able: &|s| self.now.saturating_sub(heard[usize::from(s) - 1]) <= 720,
            random: &|| {
                let mut out = Zeroizing::new([0; 32]);
                random.borrow_mut().fill_bytes(out.as_mut());
                Some(out)
            },
        };
        let outs = f(&mut signer, &env);
        self.nodes[seat - 1].signer = Some(signer);
        for out in outs {
            match out {
                SignOut::Send(frame) => self.send(seat, frame),
                SignOut::Pin { op, statement, newest, digest } => {
                    self.nodes[seat - 1].newest.insert(statement, newest);
                    let ok = !self.nodes[seat - 1].pin_fails;
                    if ok {
                        let old = self.nodes[seat - 1].pins.insert(statement, digest);
                        assert!(old.is_none_or(|d| d == digest), "one text per statement");
                    }
                    self.with(seat, |k, env| k.pinned(op, ok, env));
                }
                SignOut::Signed { statement, message, signature, .. } => {
                    assert!(verify(self.keys[0].group().key(), &message, &signature));
                    self.nodes[seat - 1].signed.push((statement, message));
                }
                SignOut::Late { seat: who } => self.nodes[seat - 1].late.push((who, self.now)),
                SignOut::Fault { seat: who, why } => self.nodes[seat - 1].faults.push((who, why)),
            }
        }
    }

    fn send(&mut self, seat: usize, frame: DipFrame) {
        if matches!(frame, DipFrame::Share(_)) {
            if self.nodes[seat - 1].mute {
                return;
            }
            assert!(self.nodes[seat - 1].unpinned || !self.nodes[seat - 1].pins.is_empty(), "a share left before its digest was stored");
        }
        self.nodes[seat - 1].sent.push(frame.clone());
        for to in (1..=self.nodes.len()).filter(|to| *to != seat) {
            if self.loss == 0 || self.rng.next_u32() % 100 >= self.loss {
                self.nodes[to - 1].inbox.push_back((u16::try_from(seat).expect("small"), frame.clone()));
            }
        }
    }

    fn settle(&mut self) {
        loop {
            let waiting: Vec<usize> = (1..=self.nodes.len()).filter(|s| !self.nodes[s - 1].inbox.is_empty()).collect();
            let Some(seat) = waiting.get(usize::try_from(self.rng.next_u32()).expect("fits") % waiting.len().max(1)) else {
                return;
            };
            let (from, frame) = self.nodes[seat - 1].inbox.pop_front().expect("one");
            let now = self.now;
            self.with(*seat, |k, env| k.frame(from, frame, now, env));
        }
    }

    fn want(&mut self, i: u8) {
        for s in 1..=self.nodes.len() {
            self.with(s, |k, env| k.want(what(i), GEN, env));
        }
    }

    fn pass(&mut self, secs: u64) {
        for _ in 0..secs.div_ceil(5) {
            self.now += 5;
            let now = self.now;
            self.nodes.iter_mut().filter(|n| n.signer.is_some()).for_each(|n| n.heard = now);
            (1..=self.nodes.len()).for_each(|s| self.with(s, |k, env| k.tick(env)));
            self.settle();
        }
    }

    fn signed(&self) -> BTreeSet<Vec<u8>> {
        self.nodes.iter().flat_map(|n| n.signed.iter().map(|(_, m)| m.clone())).collect()
    }

    fn first_in_line(&self) -> usize {
        let n = u16::try_from(self.nodes.len()).expect("small");
        usize::from((1..=n).min_by_key(|s| rank(&what(1), *s)).expect("seats"))
    }

    fn leader(&self) -> usize {
        let asked = |n: &Node| n.sent.iter().any(|f| matches!(f, DipFrame::Ask(_)));
        1 + self.nodes.iter().position(asked).expect("somebody asked")
    }

    fn deliver(&mut self, to: usize, from: usize, frame: DipFrame) {
        self.deliver_sent(to, from, frame, self.now);
    }

    fn deliver_sent(&mut self, to: usize, from: usize, frame: DipFrame, at: u64) {
        self.with(to, |k, env| k.frame(u16::try_from(from).expect("small"), frame, at, env));
    }

    /// Seat `of` opens a session of its own, with its nonce to use as it likes.
    fn rogue(&mut self, of: usize) -> (Hash, molt_daokey::OnceNonce, Commitment, DipFrame) {
        let mut session = [7; 32];
        self.rng.fill_bytes(&mut session[..30]);
        session[30..].copy_from_slice(&u16::try_from(of).expect("small").to_le_bytes());
        let (nonce, own) = commit(&self.keys[of - 1], session, b"we agree", &mut self.rng).expect("commits");
        let ask = SignAsk {
            session,
            kind: SignKind::Message,
            gen: GEN,
            reference: [1; 32],
            digest: digest(b"we agree").expect("short"),
        };
        (session, nonce, own, DipFrame::Ask(ask))
    }

    fn commit_of(&self, seat: usize) -> Commitment {
        let last = self.nodes[seat - 1].sent.iter().rev().find_map(|f| match f {
            DipFrame::Commit(b) => Some(Commitment::decode(b).expect("a commitment")),
            _ => None,
        });
        last.expect("it committed")
    }

    fn shares_sent(&self, seat: usize) -> usize {
        self.nodes[seat - 1].sent.iter().filter(|f| matches!(f, DipFrame::Share(_))).count()
    }
}

/// All builds agree who leads.
#[test]
fn the_order_is_pinned() {
    let pre = [&[22, 0, 0, 0][..], b"molt-dao-sign-order-v1", &[32, 0, 0, 0], &[5; 32], &[3, 1]].concat();
    let want: Hash = sha2::Sha256::digest(pre).into();
    assert_eq!(rank(&what(5), 0x103), want);
}

#[test]
fn t_seats_sign_a_statement() {
    for (t, n) in [(2, 2), (2, 3), (3, 5), (5, 5)] {
        let mut w = World::new(t, n, 1);
        w.want(1);
        w.settle();
        assert_eq!(w.signed(), BTreeSet::from([b"we agree".to_vec()]), "{t} of {n}, at once");
        let asks = w.nodes.iter().flat_map(|x| &x.sent).filter(|f| matches!(f, DipFrame::Ask(_))).count();
        assert_eq!(asks, 1, "one coordinator");
        assert!(w.nodes.iter().all(|x| x.faults.is_empty() && x.signed.len() == 1), "every seat has it");
        assert!(w.nodes.iter().all(|x| x.signer.as_ref().is_some_and(|k| k.open() == 0)));
    }
}

#[test]
fn a_vanished_coordinator_is_replaced() {
    let mut w = World::new(3, 5, 2);
    w.stale = true;
    for s in 1..=5 {
        w.with(s, |k, env| k.want(what(1), GEN, env));
    }
    let first = w.leader();
    w.nodes[first - 1].signer = None;
    w.settle();
    assert!(w.signed().is_empty());
    w.pass(1_000);
    assert_eq!(w.signed().len(), 1);
}

/// Still counted as present, the first in line never even asks.
#[test]
fn the_turn_passes_a_seat_that_never_asks() {
    let mut w = World::new(3, 5, 2);
    w.stale = true;
    let first = (1..=5_u16).min_by_key(|s| rank(&what(1), *s)).expect("five");
    w.nodes[usize::from(first) - 1].signer = None;
    w.want(1);
    w.settle();
    assert!(w.signed().is_empty());
    w.pass(1_000);
    assert_eq!(w.signed().len(), 1);
}

/// Off for a quarter of an hour, and online by the pills for days.
#[test]
fn a_seat_long_silent_costs_no_turn() {
    for (t, n) in [(3, 5), (2, 3)] {
        let mut w = World::new(t, n, 2);
        w.stale = true;
        let first = w.first_in_line();
        w.nodes[first - 1].signer = None;
        w.pass(900);
        let from = w.now;
        w.want(1);
        w.settle();
        while w.signed().is_empty() && w.now < from + 1_000 {
            w.pass(5);
        }
        println!("{t} of {n}: signed after {} s", w.now - from);
        assert_eq!(w.now, from, "{t} of {n}");
    }
}

/// The seats see each other differently, and each takes the first turn.
#[test]
fn seats_that_take_one_turn_give_one_message() {
    for (t, n) in [(2, 3), (3, 5), (5, 5)] {
        let mut w = World::new(t, n, 3);
        for s in 1..=usize::from(n) {
            w.with(s, |k, env| k.want(what(1), GEN, &SignEnv { able: &|_| false, ..*env }));
        }
        let asks = w.nodes.iter().flat_map(|x| &x.sent).filter(|f| matches!(f, DipFrame::Ask(_))).count();
        assert_eq!(asks, usize::from(n), "all of them lead");
        w.settle();
        let from = w.now;
        while w.signed().is_empty() && w.now < from + 1_000 {
            w.pass(5);
        }
        println!("{t} of {n}, all at once: signed after {} s", w.now - from);
        w.pass(600);
        assert_eq!(w.signed(), BTreeSet::from([b"we agree".to_vec()]));
        assert!(w.nodes.iter().all(|x| x.pins.len() <= 1 && x.faults.is_empty() && x.late.is_empty()));
        assert!(w.nodes.iter().all(|x| x.signer.as_ref().is_some_and(|k| k.open() == 0)));
    }
}

#[test]
fn two_coordinators_give_one_message() {
    let mut w = World::new(2, 3, 3);
    w.want(1);
    // another seat asks at the same time
    let other = (1..=3).find(|s| *s != w.leader()).expect("another");
    let (_, _, own, ask) = w.rogue(other);
    w.send(other, ask);
    w.send(other, DipFrame::Commit(own.encode()));
    w.settle();
    w.pass(300);
    assert_eq!(w.signed(), BTreeSet::from([b"we agree".to_vec()]));
    assert!(w.nodes.iter().all(|n| n.pins.len() <= 1 && n.faults.is_empty()));
}

#[test]
fn a_signer_refuses_what_its_chain_lacks() {
    let mut w = World::new(3, 3, 4);
    w.nodes[1].knows.clear();
    w.want(1);
    w.pass(300);
    assert!(w.signed().is_empty());
    assert!(!w.nodes[1].sent.iter().any(|f| matches!(f, DipFrame::Commit(_) | DipFrame::Share(_))));
    assert!(w.nodes.iter().all(|n| n.faults.is_empty()), "to lag is no fault");
    w.nodes[1].knows.insert(what(1), b"we agree".to_vec());
    w.pass(7_500);
    assert_eq!(w.signed().len(), 1, "it caught up");

    // the seat knows another text under this reference
    let mut w = World::new(2, 2, 4);
    w.nodes[1].knows.insert(what(1), b"we disagree".to_vec());
    w.want(1);
    w.pass(300);
    assert!(w.signed().is_empty());
}

/// The ask outran the record it speaks of: it waits, and no turn is lost.
#[test]
fn an_early_ask_is_answered_once_the_record_is_here() {
    for (late, signed) in [(100, 1), (140, 0)] {
        let mut w = World::new(3, 3, 4);
        let first = w.first_in_line();
        let slow = first % 3 + 1;
        w.nodes[slow - 1].knows.clear();
        w.want(1);
        w.pass(late);
        assert!(w.signed().is_empty());
        w.nodes[slow - 1].knows.insert(what(1), b"we agree".to_vec());
        w.pass(5);
        assert_eq!(w.signed().len(), signed, "after {late} s");
    }
}

/// Between its commitment and the package the statement stopped to hold.
#[test]
fn what_no_longer_holds_gets_no_share() {
    let mut w = World::new(2, 2, 5);
    let (_, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask);
    let named = BTreeMap::from([(1, w.commit_of(1)), (2, own)]);
    w.nodes[0].knows.clear();
    w.deliver(1, 2, DipFrame::Package(Package::new(&named).expect("a package").encode()));
    assert_eq!(w.shares_sent(1), 0);
    assert!(w.nodes[0].pins.is_empty());
}

/// The write that makes it true was still under way when the package came. One
/// nonce, one package, one share.
#[test]
fn a_package_that_came_early_is_answered_once() {
    for (wait, shares) in [(10, 1), (110, 1), (125, 0)] {
        let mut w = World::new(2, 2, 5);
        let (_, _, own, ask) = w.rogue(2);
        w.deliver(1, 2, ask);
        let named = BTreeMap::from([(1, w.commit_of(1)), (2, own)]);
        let package = DipFrame::Package(Package::new(&named).expect("a package").encode());
        w.nodes[0].knows.clear();
        w.deliver(1, 2, package.clone());
        w.pass(wait);
        assert_eq!(w.shares_sent(1), 0);
        w.nodes[0].knows.insert(what(1), b"we agree".to_vec());
        w.pass(5);
        assert_eq!(w.shares_sent(1), shares, "after {wait} s");
        w.deliver(1, 2, package);
        w.pass(60);
        assert_eq!(w.shares_sent(1), shares, "never twice");
    }
}

/// While it waits, a second package is still a fault.
#[test]
fn a_second_package_ends_the_wait() {
    let mut w = World::new(2, 3, 5);
    let (session, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask);
    let (_, third) = commit(&w.keys[2], session, b"we agree", &mut w.rng).expect("commits");
    let (_, other) = commit(&w.keys[1], session, b"we agree", &mut w.rng).expect("commits");
    let mine = w.commit_of(1);
    let pack = |b: (u16, Commitment)| DipFrame::Package(Package::new(&BTreeMap::from([(1, mine.clone()), b])).expect("a package").encode());
    w.nodes[0].knows.clear();
    w.deliver(1, 2, pack((2, own)));
    w.deliver(1, 2, pack((3, third)));
    assert_eq!(w.nodes[0].faults, [(2, SignFault::TwoPackages)]);
    w.nodes[0].knows.insert(what(1), b"we agree".to_vec());
    w.deliver(1, 2, pack((2, other)));
    w.pass(60);
    assert_eq!(w.shares_sent(1), 0);
}

#[test]
fn pause_between_the_rounds_gives_no_share() {
    for (pause, shares) in [(299, 1), (300, 0)] {
        let mut w = World::new(2, 2, 6);
        let (_, _, own, ask) = w.rogue(2);
        w.deliver(1, 2, ask);
        let named = BTreeMap::from([(1, w.commit_of(1)), (2, own)]);
        w.now += pause;
        w.deliver(1, 2, DipFrame::Package(Package::new(&named).expect("a package").encode()));
        assert_eq!(w.shares_sent(1), shares, "after {pause} s");
    }
    // and none after the mode changed
    let mut w = World::new(2, 2, 6);
    let (_, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask);
    let named = BTreeMap::from([(1, w.commit_of(1)), (2, own)]);
    w.nodes[0].signer.as_mut().expect("up").drop_sessions();
    w.deliver(1, 2, DipFrame::Package(Package::new(&named).expect("a package").encode()));
    assert_eq!(w.shares_sent(1), 0);
}

/// One text per statement, over restarts too, and none whose digest could not
/// be stored.
#[test]
fn a_seat_signs_one_text_per_statement() {
    let mut w = World::new(2, 2, 7);
    w.want(1);
    w.settle();
    assert_eq!(w.signed().len(), 1);
    for s in 0..2 {
        w.nodes[s].knows.insert(what(1), b"something else".to_vec());
        let mut signer = Signer::new(u16::try_from(s + 1).expect("small"), 2);
        signer.set_key(GEN, Some(copy(&w.keys[s])));
        w.nodes[s].signer = Some(signer);
    }
    w.want(1);
    w.pass(600);
    assert_eq!(w.signed().len(), 1);

    let mut w = World::new(2, 2, 7);
    w.nodes[0].pin_fails = true;
    w.want(1);
    w.pass(600);
    assert!(w.signed().is_empty() && w.shares_sent(1) == 0);
    w.nodes[0].pin_fails = false;
    w.pass(7_500);
    assert_eq!(w.signed().len(), 1);
}

fn said(said: Said) -> (Statement, Vec<u8>) {
    let kind = match said {
        Said::Rekey { .. } => SignKind::Rekey,
        Said::Receipt { .. } => SignKind::Receipt,
        _ => SignKind::Separate,
    };
    let (from, to) = ("aa".repeat(32), "bb".repeat(32));
    let s = molt_core::diplomacy::Statement::new(&from, Some(&to), Some(&"cc".repeat(32)), said).expect("a statement");
    let reference = hex::decode(s.reference()).expect("hex").try_into().expect("32 bytes");
    (Statement { kind, reference }, s.to_bytes())
}

/// After a loss the seat may have signed anything, so it does not even commit.
#[test]
fn a_seat_that_lost_its_pins_signs_nothing_new() {
    let mut w = World::new(2, 3, 17);
    w.nodes[1].silent = true;
    w.want(1);
    w.pass(300);
    assert_eq!(w.signed().len(), 1, "the others do");
    assert!(!w.nodes[1].sent.iter().any(|f| matches!(f, DipFrame::Ask(_) | DipFrame::Commit(_) | DipFrame::Share(_))));

    // what it still knows it repeats
    let mut w = World::new(2, 2, 17);
    w.nodes[1].silent = true;
    w.nodes[1].pins.insert(what(1), digest(b"we agree").expect("short"));
    w.want(1);
    w.pass(300);
    assert_eq!(w.signed().len(), 1);
}

/// A receipt's reference hashes all of it: partners cannot fill the store.
#[test]
fn a_reference_that_fixes_the_text_needs_no_pin() {
    let (receipt, bytes) = said(Said::Receipt { digest: "dd".repeat(32) });
    let mut w = World::idle(2, 2, 18);
    for n in &mut w.nodes {
        (n.silent, n.unpinned) = (true, true);
        n.knows.insert(receipt, bytes.clone());
    }
    for s in 1..=2 {
        w.with(s, |k, env| k.want(receipt, GEN, env));
    }
    w.pass(300);
    assert_eq!(w.signed(), BTreeSet::from([bytes]));
    assert!(w.nodes.iter().all(|n| n.pins.is_empty()));

    // but only under its own reference
    let (_, other) = said(Said::Receipt { digest: "ee".repeat(32) });
    let mut w = World::idle(2, 2, 18);
    for n in &mut w.nodes {
        n.unpinned = true;
        n.knows.insert(receipt, other.clone());
    }
    for s in 1..=2 {
        w.with(s, |k, env| k.want(receipt, GEN, env));
    }
    w.pass(300);
    assert!(w.signed().is_empty() && w.nodes.iter().all(|n| n.sent.is_empty()));
}

/// The new key signs the handover too, so its pin stays with that key.
#[test]
fn a_handover_is_pinned_under_the_new_key() {
    let (rekey, bytes) = said(Said::Rekey { gen: GEN + 1, key: "dd".repeat(32) });
    let mut w = World::idle(2, 2, 19);
    for n in &mut w.nodes {
        n.knows.insert(rekey, bytes.clone());
    }
    for s in 1..=2 {
        w.with(s, |k, env| k.want(rekey, GEN, env));
    }
    w.pass(60);
    assert_eq!(w.signed().len(), 1);
    assert!(w.nodes.iter().all(|n| n.newest[&rekey] == GEN + 1));
}

#[test]
fn the_pins_of_a_loaded_store() {
    let keys = |silent| molt_storage::DaoKeys {
        slots: Vec::new(),
        ended: Vec::new(),
        pins: vec![molt_storage::DaoPin { reference: [1; 32], generation: 1, digest: [9; 32] }],
        silent,
        floor: 0,
        lost_to: 0,
        loss: None,
        lost: false,
        confirmed: true,
    };
    let mut pins = Pins::new(&keys(1));
    assert_eq!(pins.look(&what(1), 1), Pinned::To([9; 32]));
    assert_eq!((pins.look(&what(2), 1), pins.look(&what(2), 2)), (Pinned::Unknown, Pinned::Nothing));
    pins.add(&what(2), 2, [8; 32]);
    assert_eq!(pins.look(&what(2), 2), Pinned::To([8; 32]));
    assert_eq!(Pins::new(&keys(0)).look(&what(2), 1), Pinned::Nothing);
}

/// The store takes no more: nothing new is even asked of it, until the share of
/// an old key is gone.
#[test]
fn a_full_store_of_pins_signs_nothing_new() {
    let pin = |i: usize| {
        let mut reference = [0; 32];
        reference[..8].copy_from_slice(&u64::try_from(i).expect("fits").to_le_bytes());
        molt_storage::DaoPin { reference, generation: 1, digest: [9; 32] }
    };
    let keys = molt_storage::DaoKeys {
        slots: Vec::new(),
        ended: Vec::new(),
        pins: (0..molt_storage::DAO_PINS_MAX).map(pin).collect(),
        silent: 0,
        floor: 1,
        lost_to: 0,
        loss: None,
        lost: false,
        confirmed: true,
    };
    let mut pins = Pins::new(&keys);
    let old = Statement { kind: SignKind::Message, reference: pin(3).reference };
    assert_eq!((pins.look(&old, 1), pins.look(&what(2), 2)), (Pinned::To([9; 32]), Pinned::Unknown));
    pins.keep_from(2);
    assert_eq!(pins.look(&what(2), 2), Pinned::Nothing);
}

#[test]
fn a_silent_signer_goes_last() {
    for i in 1..=6 {
        let mut w = World::idle(3, 5, 8);
        for n in &mut w.nodes {
            n.knows.insert(what(i), b"we agree".to_vec());
        }
        w.nodes[2].mute = true;
        w.nodes[3].mute = true;
        w.want(i);
        w.settle();
        w.pass(300);
        assert_eq!(w.signed().len(), 1, "named once, then left aside: {i}");
        assert!(w.nodes.iter().all(|n| n.faults.is_empty()), "silence is no fault");
    }
}

/// The silent seat commits first again, and is not named again.
#[test]
fn a_silent_seat_is_named_only_when_no_other_is_left() {
    let mut w = World::new(2, 3, 16);
    w.want(1);
    let lead = w.leader();
    w.nodes.iter_mut().for_each(|n| n.inbox.clear());
    let [silent, other] = [1, 2].map(|k| (lead - 1 + k) % 3 + 1);
    let answer = |w: &mut World, seat: usize| {
        let asked = w.nodes[lead - 1].sent.iter().rev().find_map(|f| if let DipFrame::Ask(a) = f { Some(a.session) } else { None });
        let (_, c) = commit(&w.keys[seat - 1], asked.expect("asked"), b"we agree", &mut w.rng).expect("commits");
        w.deliver(lead, seat, DipFrame::Commit(c.encode()));
        let named = w.nodes[lead - 1].sent.iter().filter_map(|f| if let DipFrame::Package(b) = f { Package::decode(b).ok() } else { None });
        named.map(|p| p.seats().any(|s| usize::from(s) == silent)).collect::<Vec<_>>()
    };
    assert_eq!(answer(&mut w, silent), [true]);
    w.now += 120;
    w.with(lead, |k, env| k.tick(env));
    assert_eq!(answer(&mut w, silent), [true], "it waits for another");
    assert_eq!(answer(&mut w, other), [true, false]);
}

/// Two of two: the other kept a share back once. Nobody else could answer, so
/// nothing is waited for the next time.
#[test]
fn a_late_seat_that_is_the_only_other_is_named_at_once() {
    for (t, n) in [(2, 2), (3, 3)] {
        let mut w = World::new(t, n, 18);
        let lead = w.first_in_line();
        let other = lead % usize::from(n) + 1;
        w.nodes[other - 1].mute = true;
        w.want(1);
        w.pass(130);
        assert!(w.nodes[lead - 1].late.iter().any(|(s, _)| usize::from(*s) == other));
        w.nodes[other - 1].mute = false;
        let i = (2..50).find(|i| usize::from((1..=n).min_by_key(|s| rank(&what(*i), *s)).expect("seats")) == lead).expect("one it leads");
        w.nodes.iter_mut().for_each(|n| drop(n.knows.insert(what(i), b"we agree".to_vec())));
        let from = w.now;
        w.want(i);
        w.settle();
        while !w.nodes[lead - 1].signed.iter().any(|(s, _)| *s == what(i)) && w.now < from + 1_000 {
            w.pass(5);
        }
        println!("{t} of {n}: signed after {} s", w.now - from);
        assert!(w.now - from <= 5, "{t} of {n}");
    }
}

/// Two of two, and the other starts a minute after the ask.
#[test]
fn a_seat_that_comes_back_is_asked_again() {
    let mut w = World::new(2, 2, 18);
    let lead = w.first_in_line();
    let other = 3 - lead;
    w.nodes[other - 1].signer = None;
    w.stale = true;
    w.want(1);
    w.pass(60);
    let asks = |w: &World| w.nodes[lead - 1].sent.iter().filter(|f| matches!(f, DipFrame::Ask(_))).count();
    assert_eq!(asks(&w), 1, "nobody is there to hear another");
    let mut signer = Signer::new(u16::try_from(other).expect("small"), 2);
    signer.set_key(GEN, Some(copy(&w.keys[other - 1])));
    w.nodes[other - 1].signer = Some(signer);
    w.want(1);
    let back = w.now;
    while w.signed().is_empty() && w.now < back + 1_000 {
        w.pass(5);
    }
    println!("signed {} s after it is back", w.now - back);
    assert!(w.now - back <= 10);
    assert_eq!(asks(&w), 2);
    assert!(w.nodes.iter().all(|n| n.faults.is_empty()));
}

#[test]
fn lost_frames_only_cost_time() {
    for seed in 0..4 {
        let mut w = World::new(3, 5, seed);
        w.loss = 20;
        w.want(1);
        w.settle();
        w.pass(7_200);
        assert_eq!(w.signed().len(), 1, "seed {seed}");
    }
}

fn altered(share: &SigShare) -> SigShare {
    let mut bytes = share.encode();
    let at = bytes.len() - 32;
    bytes[at] ^= 1;
    SigShare::decode(&bytes).expect("still a scalar")
}

/// A bad share names its sender, and the others finish without it.
#[test]
fn a_bad_share_leaves_its_sender_out() {
    let mut w = World::new(2, 3, 9);
    w.nodes[1].signer = None;
    w.nodes[2].signer = None;
    // seat 1 leads with the lying seat 2 present
    let lie = |w: &mut World| {
        let ask = w.nodes[0].sent.iter().find_map(|f| if let DipFrame::Ask(a) = f { Some(a.clone()) } else { None })?;
        let (nonce, c) = commit(&w.keys[1], ask.session, b"we agree", &mut w.rng).expect("commits");
        w.deliver(1, 2, DipFrame::Commit(c.encode()));
        let package = w.nodes[0].sent.iter().rev().find_map(|f| if let DipFrame::Package(b) = f { Some(b.clone()) } else { None })?;
        let package = Package::decode(&package).expect("a package");
        let share = nonce.sign(&w.keys[1], b"we agree", &package).expect("signs");
        w.deliver(1, 2, DipFrame::Share(altered(&share).encode()));
        Some(())
    };
    let lone = |w: &mut World| {
        w.with_present(1, vec![1, 2], |k, env| k.want(what(1), GEN, env));
    };
    lone(&mut w);
    for _ in 0..200 {
        if lie(&mut w).is_some() {
            break;
        }
        w.now += 5;
        w.with_present(1, vec![1, 2], |k, env| k.tick(env));
    }
    assert_eq!(w.nodes[0].faults, [(2, SignFault::BadShare)]);
    assert_eq!(w.nodes[0].signer.as_ref().map(|k| (k.at_fault(w.now), k.at_fault(w.now + 86_400))), Some((vec![2], vec![])));
    assert!(w.signed().is_empty());
    // left out: its asks and commitments count for nothing for a day
    let (_, _, _, ask) = w.rogue(2);
    let before = w.nodes[0].sent.len();
    w.deliver(1, 2, ask.clone());
    assert_eq!(w.nodes[0].sent.len(), before);
    let mut signer = Signer::new(3, 3);
    signer.set_key(GEN, Some(copy(&w.keys[2])));
    w.nodes[2].signer = Some(signer);
    w.with(3, |k, env| k.want(what(1), GEN, env));
    w.pass(7_500);
    assert_eq!(w.signed().len(), 1);
}

impl World {
    fn with_present(&mut self, seat: usize, up: Vec<u16>, f: impl FnOnce(&mut Signer, &SignEnv<'_>) -> Vec<SignOut>) {
        self.with(seat, |k, env| {
            let env = SignEnv { present: &|_| up.clone(), ..*env };
            f(k, &env)
        });
    }
}

/// A coordinator that sends two packages is at fault, not the seats whose
/// shares then disagree.
#[test]
fn two_packages_are_the_coordinators_fault() {
    let mut w = World::new(2, 3, 10);
    let (session, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask);
    let (_, third) = commit(&w.keys[2], session, b"we agree", &mut w.rng).expect("commits");
    let pack = |a: (u16, Commitment), b: (u16, Commitment)| {
        DipFrame::Package(Package::new(&BTreeMap::from([a, b])).expect("a package").encode())
    };
    let first = pack((2, own.clone()), (3, third.clone()));
    let mine = w.commit_of(1);
    w.deliver(1, 2, first.clone());
    w.deliver(1, 2, first);
    assert!(w.nodes[0].faults.is_empty(), "twice the same is no fault");
    w.deliver(1, 2, pack((1, mine), (2, own)));
    assert_eq!(w.nodes[0].faults, [(2, SignFault::TwoPackages)]);
    assert_eq!(w.shares_sent(1), 0, "no share for the second");
}

/// The package names another commitment for this seat than it holds: it may
/// have been asked twice.
#[test]
fn a_changed_commitment_gets_no_share_and_is_no_fault() {
    let mut w = World::new(2, 2, 11);
    let (session, _, own, ask) = w.rogue(2);
    w.deliver(1, 2, ask);
    let (_, not_mine) = commit(&w.keys[0], session, b"we agree", &mut w.rng).expect("commits");
    let package = Package::new(&BTreeMap::from([(1, not_mine), (2, own)])).expect("a package");
    w.deliver(1, 2, DipFrame::Package(package.encode()));
    assert!(w.nodes[0].faults.is_empty());
    assert_eq!((w.shares_sent(1), w.nodes[0].signer.as_ref().map(Signer::open)), (0, Some(0)));

    // one that is wrong for every seat is a fault
    let (session, _, _, ask) = w.rogue(2);
    w.deliver(1, 2, ask);
    let (_, other) = commit(&w.keys[1], session, b"we disagree", &mut w.rng).expect("commits");
    let (_, mine) = commit(&w.keys[0], session, b"we disagree", &mut w.rng).expect("commits");
    w.deliver(1, 2, DipFrame::Package(Package::new(&BTreeMap::from([(1, mine), (2, other)])).expect("a package").encode()));
    assert_eq!(w.nodes[0].faults, [(2, SignFault::BadPackage)]);
}

/// Frames may differ per recipient, so a share over another package than this
/// seat saw is nobody's fault.
#[test]
fn a_share_over_an_unknown_package_is_no_fault() {
    for package_seen in [true, false] {
        let mut w = World::new(2, 3, 12);
        let (session, _, own, ask) = w.rogue(2);
        w.deliver(1, 2, ask);
        let (nonce, third) = commit(&w.keys[2], session, b"we agree", &mut w.rng).expect("commits");
        let real = Package::new(&BTreeMap::from([(2, own), (3, third.clone())])).expect("a package");
        let made_up = Package::new(&BTreeMap::from([(1, w.commit_of(1)), (3, third)])).expect("a package");
        let share = nonce.sign(&w.keys[2], b"we agree", &made_up).expect("signs");
        w.deliver(1, 3, DipFrame::Share(share.encode()));
        assert!(w.nodes[0].faults.is_empty(), "the package may be on its way");
        if package_seen {
            w.deliver(1, 2, DipFrame::Package(real.encode()));
        }
        w.now += 301;
        w.with(1, |k, env| k.tick(env));
        assert!(w.nodes[0].faults.is_empty());
        assert_eq!(w.nodes[0].signer.as_ref().map(Signer::open), Some(0));
    }
}

/// A session is opened by the seat in its id alone.
#[test]
fn no_seat_opens_a_session_in_anothers_name() {
    let mut w = World::new(2, 3, 13);
    let (_, _, _, ask) = w.rogue(2);
    w.deliver(1, 3, ask.clone());
    assert!(w.nodes[0].sent.is_empty());
    w.deliver(1, 2, ask);
    assert_eq!(w.nodes[0].sent.len(), 1);
}

/// Seats that open sessions and never finish them take no place for good.
#[test]
fn idle_sessions_are_bounded_and_give_way() {
    let mut w = World::new(2, 9, 14);
    for i in 1..=40_u8 {
        w.nodes[0].knows.insert(what(i), b"we agree".to_vec());
    }
    let ask_all = |w: &mut World, seats: std::ops::RangeInclusive<usize>| {
        for of in seats {
            for i in 1..=40 {
                let (_, _, _, ask) = w.rogue(of);
                let DipFrame::Ask(mut ask) = ask else { unreachable!() };
                ask.reference = [i; 32];
                w.deliver(1, of, DipFrame::Ask(ask));
            }
        }
    };
    ask_all(&mut w, 2..=8);
    let open = |w: &World| w.nodes[0].signer.as_ref().map(Signer::open);
    assert!(open(&w).is_some_and(|n| n == 14), "2 of each seat: {:?}", open(&w));
    // others commit, so the seats that lead are the ones that fail
    let ids: Vec<_> = w.nodes[0].sent.iter().filter_map(|f| if let DipFrame::Commit(b) = f { Commitment::decode(b).ok() } else { None }).collect();
    for c in ids {
        let (_, other) = commit(&w.keys[8], *c.session(), b"we agree", &mut w.rng).expect("commits");
        w.deliver(1, 9, DipFrame::Commit(other.encode()));
    }
    w.now += 301;
    w.with(1, |k, env| k.tick(env));
    assert_eq!(open(&w), Some(0));
    ask_all(&mut w, 2..=8);
    let before = w.nodes[0].sent.len();
    let (_, _, _, honest) = w.rogue(9);
    w.deliver(1, 9, honest);
    assert_eq!(w.nodes[0].sent.len(), before + 1, "a seat that never failed gets a place");
}

#[test]
fn foreign_bytes_never_panic() {
    let mut w = World::new(2, 3, 15);
    w.want(1);
    w.settle();
    w.want(1);
    let mut frames: Vec<Vec<u8>> = w
        .nodes
        .iter()
        .flat_map(|n| &n.sent)
        .filter_map(|f| match f {
            DipFrame::Commit(b) | DipFrame::Package(b) | DipFrame::Share(b) => Some(b.clone()),
            _ => None,
        })
        .collect();
    frames.push(Vec::new());
    for base in frames {
        for i in 0..=base.len() {
            let mut b = base.clone();
            match b.get_mut(i) {
                Some(x) => *x ^= 0x81,
                None => b.push(0),
            }
            for from in [0, 1, 2, 3, 4, u16::MAX] {
                for f in [DipFrame::Commit(b.clone()), DipFrame::Package(b.clone()), DipFrame::Share(b.clone())] {
                    w.deliver(1, from.into(), f);
                }
            }
        }
    }
    assert!(w.nodes[0].faults.is_empty() || w.nodes[0].signed.len() == 1);
}
