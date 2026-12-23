// SPDX-License-Identifier: GPL-3.0-or-later

//! Random Diplomacy chains against a second writing of the fold's rules, on
//! every road a seat can reach a state by; and whatever JSON a block may hold.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::chain::{BLOCK_V2_FEATURE, CONSULATE_FEATURE};
use molt_core::diplomacy::{self, Effect, DIPLOMACY_FEATURE};
use molt_core::{consulate, CheckpointState, Surface};
use serde_json::{json, Value};

use super::diplomacy_tests::{cut_of, group, init, message, mode, record_at, shown};
use super::test_support::*;
use super::*;

const BOTH: [&str; 2] = ["a", "b"];

struct Rng(u64);

impl Rng {
    fn n(&mut self, m: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % m.max(1)
    }

    fn at(&mut self, len: usize) -> usize {
        usize::try_from(self.n(u64::try_from(len).expect("small"))).expect("small")
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.at(all.len())]
    }

    /// `v`, or a neighbour now and then.
    fn near(&mut self, v: u32) -> u32 {
        match self.n(9) {
            0 => v.saturating_sub(1).max(1),
            1 => v + 1,
            _ => v,
        }
    }
}

fn hx(n: u64, width: usize) -> String {
    format!("{n:0width$x}")
}

fn change(id: u64, payload: Value) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Diplomacy, payload }
}

fn base(names: &[&str]) -> Builder {
    let mut b = Builder::new_with_features(names, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", DIPLOMACY_FEATURE, &BOTH);
    b.commit_org(2, "set_features", CONSULATE_FEATURE, &BOTH);
    b
}

struct Init {
    id: u64,
    gen: u32,
    compromise: bool,
}

#[derive(Clone)]
struct Partner {
    id: u64,
    rev: u32,
    pk: String,
    nonce: String,
}

/// The rules of the fold, written a second time and by another structure.
#[derive(Default)]
struct Model {
    init: Option<Init>,
    /// Id, generation, key; the oldest first.
    keys: Vec<(u64, u32, String)>,
    profile: Option<(u64, u32)>,
    /// Id, rev, value, off rev.
    mode: Option<(u64, u32, String, u32)>,
    contacts: BTreeMap<String, Partner>,
    limits: BTreeMap<String, (u64, u32)>,
    /// Id, message id, peer; the oldest first.
    messages: Vec<(u64, String, String)>,
    cancels: BTreeMap<String, u64>,
    /// Id, peer, history kept; the oldest first.
    separations: Vec<(u64, String, bool)>,
}

impl Model {
    fn gen(&self) -> u32 {
        self.keys.last().map_or(0, |k| k.1)
    }

    fn given_up(&self) -> bool {
        self.init.as_ref().is_some_and(|i| i.compromise && i.gen > self.gen())
    }

    fn is_off(&self) -> bool {
        self.mode.as_ref().is_some_and(|m| m.2 == "off")
    }

    fn off_rev(&self) -> u32 {
        self.mode.as_ref().map_or(0, |m| m.3)
    }

    fn separated(&self, peer: &str) -> bool {
        self.separations.iter().any(|s| s.1 == peer)
    }

    fn active(&self, peer: &str) -> bool {
        self.contacts.contains_key(peer) && !self.separated(peer)
    }

    /// The proposals that left an entry.
    fn ids(&self) -> BTreeSet<u64> {
        let mut out: BTreeSet<u64> = self.keys.iter().map(|k| k.0).collect();
        out.extend(self.init.iter().map(|i| i.id));
        out.extend(self.profile.iter().map(|p| p.0));
        out.extend(self.mode.iter().map(|m| m.0));
        out.extend(self.contacts.values().map(|c| c.id));
        out.extend(self.limits.values().map(|l| l.0));
        out.extend(self.messages.iter().map(|m| m.0));
        out.extend(self.cancels.values());
        out.extend(self.separations.iter().map(|s| s.0));
        out
    }

    /// Whether the operation takes; `proven` is the truth about a record.
    fn apply(&mut self, id: u64, p: &Value, proven: bool) -> bool {
        let text = |f: &str| p[f].as_str().unwrap_or_default().to_string();
        let num = |f: &str| p[f].as_u64().and_then(|n| u32::try_from(n).ok()).expect("a number");
        let op = text("op");
        let compromise = op == "key_init" && text("reason") == "compromise";
        if self.is_off() && !compromise && op != "mode" && op != "separate" {
            return false;
        }
        match op.as_str() {
            "key_init" => self.key_init(id, num("gen"), compromise),
            "key_set" => proven && self.key_set(id, num("gen"), p["init"].as_u64(), p["dao"][0].as_str().expect("a key")),
            "profile" => {
                let next = num("rev") == self.profile.map_or(0, |p| p.1) + 1;
                if next {
                    self.profile = Some((id, num("rev")));
                }
                next
            }
            "mode" => {
                let off_rev = if text("value") == "off" { num("rev") } else { self.off_rev() };
                let fits = num("rev") == self.mode.as_ref().map_or(0, |m| m.1) + 1 && num("off_rev") == off_rev;
                if fits {
                    self.mode = Some((id, num("rev"), text("value"), off_rev));
                }
                fits
            }
            "contact" => self.contact(&text("peer"), Partner { id, rev: num("rev"), pk: text("pk"), nonce: text("nonce") }),
            "limit" => {
                let peer = text("peer");
                let fits = self.active(&peer) && num("rev") == self.limits.get(&peer).map_or(0, |l| l.1) + 1;
                if fits {
                    self.limits.insert(peer, (id, num("rev")));
                }
                fits
            }
            "message" => self.message(id, text("id"), text("peer"), num("epoch")),
            "cancel" => {
                let known = self.messages.iter().any(|m| m.1 == text("id")) && !self.cancels.contains_key(&text("id"));
                if known {
                    self.cancels.insert(text("id"), id);
                }
                known
            }
            "separate" => self.separate(id, text("peer"), text("history") == "keep"),
            "purge" => {
                let Some(at) = self.separations.iter().position(|s| s.1 == text("peer") && s.2) else { return false };
                self.separations.remove(at);
                self.separations.push((id, text("peer"), false));
                true
            }
            _ => panic!("{op}"),
        }
    }

    fn key_init(&mut self, id: u64, gen: u32, compromise: bool) -> bool {
        if compromise && gen == self.gen() && self.keys.len() == 2 && !self.given_up() {
            self.keys.remove(0);
            return true;
        }
        let takes = gen == self.gen() + 1 && (compromise || !self.given_up());
        if takes {
            self.init = Some(Init { id, gen, compromise });
        }
        takes
    }

    fn key_set(&mut self, id: u64, gen: u32, init: Option<u64>, key: &str) -> bool {
        let voted = self.init.as_ref().is_some_and(|i| Some(i.id) == init && i.gen == gen);
        if !voted || gen != self.gen() + 1 || self.keys.iter().any(|k| k.2 == key) {
            return false;
        }
        if self.given_up() {
            self.keys.clear();
        }
        self.keys.push((id, gen, key.to_string()));
        if self.keys.len() > 2 {
            self.keys.remove(0);
        }
        true
    }

    fn contact(&mut self, peer: &str, new: Partner) -> bool {
        if self.separated(peer) {
            return false;
        }
        let fits = match self.contacts.get(peer) {
            Some(c) => new.rev == c.rev + 1 && new.nonce == c.nonce,
            None => {
                let active = self.contacts.keys().filter(|p| !self.separated(p)).count();
                new.rev == 1 && active < 64 && self.contacts.values().all(|c| c.nonce != new.nonce)
            }
        };
        let elsewhere = self.contacts.iter().any(|(p, c)| p != peer && !self.separated(p) && c.pk == new.pk);
        let takes = fits && !elsewhere && self.keys.iter().all(|k| k.2 != new.pk);
        if takes {
            self.contacts.insert(peer.to_string(), new);
        }
        takes
    }

    fn message(&mut self, id: u64, message: String, peer: String, epoch: u32) -> bool {
        let takes = self.active(&peer) && epoch == self.off_rev() && self.messages.iter().all(|m| m.1 != message);
        if takes {
            self.messages.push((id, message, peer));
            if self.messages.len() > 128 {
                let old = self.messages.remove(0);
                self.cancels.remove(&old.1);
            }
        }
        takes
    }

    fn separate(&mut self, id: u64, peer: String, keep: bool) -> bool {
        if !self.active(&peer) {
            return false;
        }
        self.limits.remove(&peer);
        self.separations.push((id, peer, keep));
        if self.separations.len() > 64 {
            let old = self.separations.remove(0).1;
            self.contacts.remove(&old);
            for (_, message, _) in self.messages.iter().filter(|m| m.2 == old) {
                self.cancels.remove(message);
            }
            self.messages.retain(|m| m.2 != old);
        }
        true
    }
}

/// Draws operations that often fit the model's state and often do not.
struct Draw<'a> {
    g: Rng,
    b: &'a Builder,
    /// A republic with another seat, for foreign attestations.
    other: &'a Builder,
    peers: u64,
    /// Fills the group up instead of trying everything.
    wide: bool,
}

impl Draw<'_> {
    fn payload(&mut self, m: &Model) -> (Value, bool) {
        let peer = self.g.n(self.peers) + 1;
        let p = match self.g.n(if self.wide { 60 } else { 18 }) {
            0 | 14 if m.gen() >= 2 => init(m.gen(), "compromise"),
            0 | 1 | 14 => {
                let gen = self.g.near(m.gen() + 1);
                init(gen, if gen == 1 { "first" } else { self.g.of(&["planned", "planned", "compromise"]) })
            }
            2..=4 | 15 => return self.record(m),
            5 => {
                let rev = self.g.near(m.profile.map_or(0, |p| p.1) + 1);
                json!({ "op": "profile", "rev": rev, "name": "n", "desc": "", "logo": false })
            }
            6 | 7 => {
                let rev = self.g.near(m.mode.as_ref().map_or(0, |x| x.1) + 1);
                let value = if m.is_off() { self.g.of(&["on", "paused"]) } else { self.g.of(&["on", "paused", "off"]) };
                let off_rev = if value == "off" { rev } else { m.off_rev() };
                mode(rev, value, off_rev + u32::from(self.g.n(12) == 0))
            }
            8..=10 => self.contact(m, peer),
            11 | 16 | 17 => self.ending(m, &hx(peer, 16)),
            12 => {
                let known = m.messages.get(self.g.at(130));
                json!({ "op": "cancel", "id": known.map_or(hx(3, 64), |x| x.1.clone()) })
            }
            n if self.wide && n % 4 == 0 => json!({ "op": "separate", "peer": hx(peer, 16), "history": "keep" }),
            n if self.wide && n % 4 == 1 => self.contact(m, peer),
            _ => self.message(m),
        };
        (p, false)
    }

    fn record(&mut self, m: &Model) -> (Value, bool) {
        let gen = self.g.near(m.gen() + 1);
        let vote = m.init.as_ref().map_or(1, |i| i.id) + u64::from(self.g.n(10) == 0);
        let nonce = [self.g.of(&[1, 2, 3]); 32];
        let kind = self.g.n(20);
        let mut p = match kind {
            0 => record_at(self.other, gen, vote, 2, nonce, &|m| m),
            1 => record_at(self.b, gen, vote + 1, 2, nonce, &|m| m),
            2 => record_at(self.b, gen + 1, vote, 2, nonce, &|m| m),
            3 => record_at(self.b, gen, vote, 3, nonce, &|m| m),
            4 => record_at(self.b, gen, vote, 2, nonce, &|m| [m, vec![0]].concat()),
            _ => record_at(self.b, gen, vote, 2, nonce, &|m| m),
        };
        (p["init"], p["gen"]) = (json!(vote), json!(gen));
        match kind {
            5 => p["attest"][2] = p["attest"][0].clone(),
            6 => p["transcript"] = json!("06".repeat(32)),
            7 => p["run"] = json!("aa".repeat(32)),
            8 => p["dao"][1] = p["dao"][0].clone(),
            _ => {}
        }
        (p, kind > 8)
    }

    fn contact(&mut self, m: &Model, peer: u64) -> Value {
        let known = m.contacts.get(&hx(peer, 16));
        let rev = self.g.near(known.map_or(1, |c| c.rev + 1));
        let nonce = match known {
            _ if self.g.n(15) == 0 => hx(5_000 + self.g.n(4), 64),
            Some(c) => c.nonce.clone(),
            None => hx(5_000 + self.g.n(1 << 40), 64),
        };
        let pk = match self.g.n(20) {
            0 => hx(900 + self.g.n(self.peers), 64),
            1 => m.keys.last().map_or(hx(1, 64), |k| k.2.clone()),
            _ => hx(900 + peer, 64),
        };
        json!({ "op": "contact", "peer": hx(peer, 16), "rev": rev, "pk": pk, "name": "p", "nonce": nonce,
                "relays": ["wss://a.example"] })
    }

    fn ending(&mut self, m: &Model, peer: &str) -> Value {
        match self.g.n(3) {
            0 => json!({ "op": "separate", "peer": peer, "history": self.g.of(&["keep", "delete"]) }),
            1 => {
                let ended = m.separations.get(self.g.at(m.separations.len() + 1)).map_or(peer, |s| s.1.as_str());
                json!({ "op": "purge", "peer": ended })
            }
            _ => {
                let rev = self.g.near(m.limits.get(peer).map_or(0, |l| l.1) + 1);
                json!({ "op": "limit", "peer": peer, "rev": rev, "bytes": 2_048, "was": 5_000_000, "saw": 0 })
            }
        }
    }

    fn message(&mut self, m: &Model) -> Value {
        let id = if self.g.n(9) == 0 { self.g.n(5) } else { self.g.n(1 << 40) + 9 };
        let mut p = message(id, self.g.near(m.off_rev() + 1) - 1);
        let active: Vec<_> = m.contacts.keys().filter(|p| m.active(p)).collect();
        if !active.is_empty() && self.g.n(9) > 0 {
            p["peer"] = json!(active[self.g.at(active.len())]);
        }
        p
    }

    fn consulate(&mut self, state: &CheckpointState) -> Value {
        let list = state.applied.iter().find(|(s, _)| *s == Surface::Consulate).map(|(_, l)| l.clone());
        let m = consulate::mode_of(&list.unwrap_or_default());
        let key = hx(self.g.n(4), 16);
        match self.g.n(4) {
            0 => {
                let (rev, value) = (m.rev + 1, self.g.of(&["on", "paused", "off"]));
                mode(rev, value, if value == "off" { rev } else { m.off_rev })
            }
            1 => json!({ "op": "key_revoke", "key": key }),
            2 => json!({ "op": "discard", "request": hx(self.g.n(30), 64), "key": key }),
            _ => json!({ "op": "message", "id": hx(self.g.n(30), 64), "key": key }),
        }
    }
}

fn reread(state: &CheckpointState) -> CheckpointState {
    serde_json::from_slice(&serde_json::to_vec(state).expect("write")).expect("read")
}

fn ids(group: &[(u64, Value)]) -> BTreeSet<u64> {
    group.iter().map(|(id, _)| *id).collect()
}

/// What a round leaves: its chain, the model at its end, a seat that took
/// every block as it came.
struct Round {
    b: Builder,
    model: Model,
    seat: crate::State,
    top: u64,
    /// The operations that took.
    took: BTreeSet<String>,
}

/// Every block's effect, vote check and group against the model's, and every
/// state is one a cut may hand on.
fn grow(d: &mut Draw<'_>, steps: u64) -> Round {
    let mut b = d.b.clone();
    let mut model = Model::default();
    let mut seat = genesis_seat("c", &b, b.blocks.clone());
    let mut state = checkpoint_state(&b.blocks, 2).expect("state");
    let mut took = BTreeSet::new();
    for h in 3..steps {
        if d.g.n(12) == 0 {
            let payload = d.consulate(&state);
            b.commit(ChainChange::Applied { proposal_id: h, surface: Surface::Consulate, payload }, &BOTH);
        } else if d.g.n(90) == 0 {
            b.commit_restored("c", &hx(h, 64), &BOTH);
        } else {
            let (p, proven) = d.payload(&model);
            let refusal = seat.diplomacy_refusal(&p);
            let takes = model.apply(h, &p, proven);
            seat.receive_block(b.commit(change(h, p.clone()), &BOTH));
            let effect = seat.diplomacy_effect(h).expect("an effect");
            assert_eq!((effect == Effect::Took, refusal.is_none()), (takes, takes), "{h}: {effect:?} {p}");
            if takes {
                let late = p["op"] == "key_init" && model.init.as_ref().map_or(true, |i| i.id != h);
                took.insert(if late { "late loss".to_string() } else { p["op"].to_string() });
            }
        }
        let block = b.blocks.last().expect("a block");
        seat.receive_block(block.clone());
        fold_one(&mut state, block, None).expect("folds");
        assert_eq!(ids(&seat.chain.diplomacy.group), model.ids(), "at {h}");
        assert_eq!(group(&state), seat.chain.diplomacy.group);
        for honest in [super::diplomacy::check_blob(&state), super::consulate::check_blob(&state)] {
            assert_eq!(honest, Ok(()), "at {h}");
        }
    }
    Round { b, model, seat, top: steps - 1, took }
}

/// A seat on any cut, one that got the blocks out of order, and one that came
/// back from another branch end where the whole chain does.
fn every_road(d: &mut Draw<'_>, r: &mut Round) {
    let (blocks, top) = (&r.b.blocks, r.top);
    let want = checkpoint_state_hash(&checkpoint_state(blocks, top).expect("folds"));
    let whole = genesis_seat("a", &r.b, blocks.clone());
    assert_eq!(shown(&whole, 3..=top), shown(&r.seat, 3..=top));
    for upto in (2..top).step_by(if d.wide { 97 } else { 13 }) {
        let at = usize::try_from(upto).expect("small") + 1;
        let cut = reread(&checkpoint_state(&blocks[..at], upto).expect("state"));
        let state = fold_state(cut, &blocks[at..], top).expect("suffix");
        assert_eq!(checkpoint_state_hash(&state), want, "cut {upto}");
    }

    let mut late = genesis_seat("c", &r.b, blocks[..3].to_vec());
    let mut rest = blocks[3..].to_vec();
    for window in rest.chunks_mut(12) {
        for i in (1..window.len()).rev() {
            window.swap(i, d.g.at(i + 1));
        }
    }
    for block in rest {
        late.receive_block(block);
    }
    assert_eq!(late.chain.head.as_ref().map(|h| h.height), Some(top), "all arrived");
    assert_eq!(late.chain.diplomacy, r.seat.chain.diplomacy);
    assert_eq!(late.chain.consulate, r.seat.chain.consulate);

    let other = grow(d, top / 2);
    r.seat.adopt_chain(other.b.blocks.clone());
    assert_eq!(r.seat.chain.diplomacy, other.seat.chain.diplomacy);
    r.seat.adopt_chain(blocks.clone());
    assert_eq!(r.seat.chain.diplomacy, whole.chain.diplomacy);
}

/// A sealed cut and thirty blocks on it: a pruned seat, one restored from the
/// cut's bytes, and one on the whole chain.
fn over_a_cut(d: &mut Draw<'_>, r: &mut Round) {
    let (blob, cut) = cut_of(&r.b);
    let mut on = r.b.clone();
    on.push(cut.clone());
    let mut pruned = genesis_seat("a", &r.b, r.b.blocks.clone());
    pruned.receive_block(cut.clone());
    assert!(pruned.chain.checkpoint_blob.is_some(), "pruned");
    let blob = reread(&blob);
    let mut restored = genesis_seat("b", &r.b, Vec::new());
    restored.set_checkpoint_blob(Some(blob.clone()));
    restored.adopt_chain(vec![cut]);
    for h in r.top + 2..r.top + 30 {
        let (p, proven) = d.payload(&r.model);
        let takes = r.model.apply(h, &p, proven);
        let block = on.commit(change(h, p), &BOTH);
        pruned.receive_block(block.clone());
        restored.receive_block(block);
        assert_eq!(pruned.diplomacy_effect(h) == Some(Effect::Took), takes);
    }
    let above = usize::try_from(r.top + 1).expect("small");
    verify_suffix_chain(&blob, &on.blocks[above..], &on.republic_id, None).expect("suffix");
    let full = genesis_seat("c", &on, on.blocks.clone());
    assert_eq!(full.chain.diplomacy.group, pruned.chain.diplomacy.group);
    assert_eq!(restored.chain.diplomacy, pruned.chain.diplomacy);
    assert_eq!(restored.chain.consulate.group, full.chain.consulate.group);
    assert_eq!(ids(&pruned.chain.diplomacy.group), r.model.ids());
}

/// Every third round fills the group past its bounds.
fn rounds(from: u64, to: u64) -> BTreeSet<String> {
    let (b, other) = (base(&["a", "b", "c"]), base(&["a", "b", "x"]));
    let mut took = BTreeSet::new();
    for round in from..to {
        let wide = round % 3 == 2;
        let g = Rng(0x9e37_79b9_7f4a_7c15 ^ ((round + 1) * 7_919));
        let mut d = Draw { g, b: &b, other: &other, peers: if wide { 200 } else { 6 }, wide };
        let mut r = grow(&mut d, if wide { 420 } else { 110 });
        verify_chain(&r.b.blocks).expect("verifies");
        every_road(&mut d, &mut r);
        over_a_cut(&mut d, &mut r);
        took.append(&mut r.took);
    }
    took
}

#[test]
fn random_histories_follow_the_model() {
    let took = rounds(0, 5);
    assert_eq!(took.len(), 11, "every operation, and a late loss: {took:?}");
}

#[test]
#[ignore = "a minute"]
fn many_random_histories_follow_the_model() {
    assert_eq!(rounds(5, 65).len(), 11);
}

/// Whatever JSON a block holds, every road gives one verdict, and writing and
/// reading it again changes neither that nor the signed bytes.
#[test]
fn hostile_json_has_one_verdict() {
    let b = base(&["a", "b", "c"]);
    let mut g = Rng(77);
    let (one, two) = (hx(1, 16), hx(2, 64));
    let valid = [
        init(1, "first"),
        record_at(&b, 1, 3, 2, [9; 32], &|m| m),
        mode(1, "off", 1),
        message(1, 0),
        json!({ "op": "contact", "peer": one, "rev": 1, "pk": two, "name": "é", "nonce": two, "relays": ["wss://a"] }),
        json!({ "op": "limit", "peer": one, "rev": 1, "bytes": 1024, "was": 5_000_000, "saw": 0 }),
        json!({ "op": "separate", "peer": one, "history": "keep" }),
        json!({ "op": "purge", "peer": one }),
        json!({ "op": "cancel", "id": two }),
        json!({ "op": "profile", "rev": 1, "name": "n", "desc": "", "logo": true }),
    ];
    let odd = [
        "1.0", "1e0", "-0", "-1", "4294967296", "18446744073709551616", "0", "1", "true", "null", "\"\"", "\"1\"",
        "[]", "{}", "\"\\u0041\"", "{\"first\":null}", "{\"off\":null}", "[\"off\"]", "0.1", "1E400",
        "\"a\\u0301\"", "\"\\u202e\"", "\"\\u0085\"", "\"\\ud83d\\ude00\"", "\"AA\"", "[null]",
    ];
    let (mut good, mut bad) = (0, 0);
    for i in 0..6_000 {
        let fields = valid[g.at(valid.len())].as_object().expect("an object").clone();
        let mut parts: Vec<(String, String)> = fields.iter().map(|(k, v)| (k.clone(), v.to_string())).collect();
        let at = g.at(parts.len());
        let (key, value) = (parts[at].0.clone(), g.of(&odd).to_string());
        match g.n(5) {
            0 => parts[at].1 = value,
            1 => parts.push((key, value)),
            2 => parts.insert(0, (key, value)),
            3 => {
                parts.remove(at);
            }
            _ => parts.push((format!("zz{}", g.n(3)), value)),
        }
        for k in (1..parts.len()).rev() {
            parts.swap(k, g.at(k + 1));
        }
        let raw: Vec<String> = parts.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        let raw = format!("{{{}}}", raw.join(","));
        let Ok(p) = serde_json::from_str::<Value>(&raw) else { continue };
        let sent = change(9, p.clone());
        let back: ChainChange = serde_json::from_slice(&serde_json::to_vec(&sent).expect("write")).expect("read");
        assert_eq!(sent, back, "{raw}");
        let signed = |c: &ChainChange| signing_bytes(&b.republic_id, 3, "p", c, Some(1));
        assert_eq!(signed(&sent), signed(&back));
        let ok = diplomacy::check(&p).is_ok();
        *(if ok { &mut good } else { &mut bad }) += 1;
        if i % 40 == 0 {
            let mut on = b.clone();
            let block = on.commit(sent, &BOTH);
            assert_eq!(verify_chain(&on.blocks).is_ok(), ok, "{raw}");
            let mut st = genesis_seat("c", &b, b.blocks.clone());
            st.receive_block(block);
            assert_eq!(st.chain.head.as_ref().map(|h| h.height) == Some(3), ok, "{raw}");
        }
    }
    assert!(good > 100 && bad > 100, "{good} {bad}");
}

/// Seats enough to seal a cut cannot hand on a group they made up.
#[test]
fn a_cut_with_a_group_no_fold_makes_is_refused() {
    let b = base(&["a", "b", "c"]);
    let top = b.blocks.last().expect("blocks").height;
    let key = record_at(&b, 1, 3, 2, [1; 32], &|m| m);
    let mut extra = key.clone();
    extra["zz"] = json!(1);
    let contact = |i: u64| {
        json!({ "op": "contact", "peer": hx(i, 16), "rev": 1, "pk": hx(i, 64), "name": "n", "nonce": hx(i, 64),
                "relays": ["ws://a"] })
    };
    let groups = [
        (vec![(5, key.clone())], true),
        (vec![(5, key.clone()), (6, key)], false),
        (vec![(5, extra)], false),
        (vec![(5, json!({ "op": "nonsense" }))], false),
        (vec![], false),
        ((0..64).map(|i| (10 + i, contact(i))).collect(), true),
        ((0..65).map(|i| (10 + i, contact(i))).collect(), false),
    ];
    for (i, (list, good)) in groups.into_iter().enumerate() {
        let mut blob = checkpoint_state(&b.blocks, top).expect("state");
        blob.applied.push((Surface::Diplomacy, list));
        let cut = b.seal(top + 1, ChainChange::Checkpoint { upto: top, state_hash: checkpoint_state_hash(&blob) }, &BOTH);
        let said = verify_suffix_chain(&blob, &[cut], &b.republic_id, None).map(|h| h.height);
        assert_eq!(said.is_ok(), good, "group {i}: {said:?}");
    }
}
