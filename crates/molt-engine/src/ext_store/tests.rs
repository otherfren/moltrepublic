// SPDX-License-Identifier: GPL-3.0-or-later

//! Several seats with real files exchange real frames; the clock and the
//! wire are the test's.

use std::collections::BTreeSet;
use std::path::PathBuf;

use molt_core::chain::{BLOCK_V2_FEATURE, CONSULATE_FEATURE};
use molt_core::ext_store::{
    content_digest, request_id, version_id, Cancel, Closed, ClosedKind, Confirm, Content, ExtRecord, ExtText, Intake, Mark,
    Request, Role,
};
use molt_core::{ChainChange, HeightHash, ProposalId, ProposalRecord, ProposalState, Surface, WorkspaceEvent};
use molt_net::ext_frames::{record_frames, summary_frames, want_frame, ExtFrame, Hash, RowDigest, PART_LEN};
use molt_storage::consulate_key::ConsulateKey;
use molt_storage::ext_files::{ExtChange, ExtIndex};
use molt_storage::identity_sign;
use serde_json::{json, Value};

use molt_core::consulate::ConsulateRefusal as Why;

use super::consulate::Life;
use super::shelf::{hash_of, Load, Tomb, INDEX_MAX, ROOTS_MAX, TOMBS_MAX};
use super::sync::{FRAMES_BURST, SERVE_BYTES, SUMMARY_SECS, WANTS_PER_HOUR};
use super::*;
use crate::chain::membership_tests::heard;
use crate::chain::test_support::{wire, Builder};

mod asked;
mod bots;
mod capabilities;
mod check;
mod check_disk;
mod check_fair;
mod check_files;
mod check_life;
mod check_turns;
mod files;
mod member_files;
mod life;
mod messages;
mod outbox;
mod repair;
mod size;

const T0: u64 = 1_800_000_000;
const RETENTION: u64 = 259_200;

struct Seat {
    /// So far ahead its clock is, seconds; the running clock is right.
    ahead: i64,
    /// It was set: the running clock is the world's from then on.
    was_set: bool,
    name: String,
    st: State,
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    up: bool,
    slow_disk: bool,
}

impl State {
    // The simulated clock can outrun the real writer. Finish submitted work at a known point.
    pub(crate) fn finish_book_writes(&mut self) {
        if let Some(o) = self.ext.open.as_mut() {
            Self::ext_written(o, true);
        }
        if let Some(o) = self.ext_bots.open.as_mut() {
            Self::ext_written(o, true);
        }
        if let Some(o) = self.dip.ext.open.as_mut() {
            Self::ext_written(o, true);
        }
    }

    fn note_released(&mut self, id: &str, version: Option<&str>) {
        let now = self.presence_now();
        self.with_ext(|_, o| Self::ext_note_released(o, hash_of(id), version, now));
    }
}

/// Seats on one wire.
struct World {
    b: Builder,
    seats: Vec<Seat>,
    key: ConsulateKey,
    now: u64,
    /// Every frame sent: its sender and its bytes.
    log: Vec<(String, Vec<u8>)>,
    next: u64,
    _rt: tokio::runtime::Runtime,
}

fn applied(id: u64, payload: Value) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Consulate, payload }
}

fn key_set(key: &ConsulateKey) -> Value {
    json!({
        "op": "key_set", "key": key.id(), "rev": 1, "gen": 1, "pk": key.pk(), "past": [], "overlap_secs": 0, "desc": "",
        "limits": { "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
    })
}

impl Seat {
    /// What its clock shows at `now`.
    fn sets_clock(&mut self, now: u64) -> u64 {
        let shown = now.saturating_add_signed(self.ahead);
        self.st.presence.clock_override = Some(shown);
        self.was_set |= self.ahead != 0;
        if self.was_set {
            self.st.ext.mono = Some(now);
        }
        shown
    }
}

impl World {
    /// `names` with threshold 2, one API key, everybody up and caught up.
    fn new(names: &[&str]) -> Self {
        let mut w = Self::cold(names);
        w.run(5);
        for s in &w.seats {
            assert!(s.st.ext_synced(), "{} is not caught up", s.name);
        }
        w
    }

    fn cold(names: &[&str]) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let guard = rt.enter();
        let mut b = Builder::new_with_features(names, 2, &[BLOCK_V2_FEATURE], false);
        let signers = &names[..2];
        b.commit_org(1, "set_features", CONSULATE_FEATURE, signers);
        let key = ConsulateKey::draw().expect("random");
        b.commit(applied(2, key_set(&key)), signers);
        let seats = names.iter().map(|n| Self::seat(&b, n, names)).collect();
        drop(guard);
        Self { b, seats, key, now: T0, log: Vec::new(), next: 100, _rt: rt }
    }

    fn seat(b: &Builder, name: &str, names: &[&str]) -> Seat {
        let (mut st, tmp, dir) = crate::tests::stored_chain_signer(b, name, names);
        st.ext.sent = Some(Vec::new());
        Seat { ahead: 0, was_set: false, name: name.to_string(), st, _tmp: tmp, dir, up: true, slow_disk: false }
    }

    fn at(&self, name: &str) -> usize {
        self.seats.iter().position(|s| s.name == name).expect("a seat")
    }

    fn st(&mut self, name: &str) -> &mut State {
        let i = self.at(name);
        &mut self.seats[i].st
    }

    fn open(&mut self, name: &str) -> &mut Open {
        self.st(name).ext.open.as_mut().expect("open")
    }

    fn life(&mut self, name: &str, id: &str) -> Option<Life> {
        self.open(name).shelf.root(&hash_of(id)).map(|e| e.life.clone())
    }

    fn closed(&mut self, name: &str, id: &str) -> Option<Closed> {
        self.life(name, id).expect("held").closed
    }

    fn mark(&mut self, name: &str, id: &str, by: &str) -> Option<Mark> {
        let e = self.open(name).shelf.root(&hash_of(id))?;
        let found = e.records().find_map(|h| match &h.rec {
            ExtRecord::Mark(m) if m.by == by => Some(m.clone()),
            _ => None,
        });
        found
    }

    fn card(&mut self, name: &str, id: u64, payload: &Value) {
        self.st(name).proposals.insert(id, ProposalRecord::new(Surface::Consulate, payload.clone(), "b".into()));
    }

    /// Everybody's presence as the wire would show it.
    fn see(&mut self) {
        let up: Vec<String> = self.seats.iter().filter(|s| s.up).map(|s| s.name.clone()).collect();
        for s in self.seats.iter_mut().filter(|s| s.up) {
            let now = s.sets_clock(self.now);
            for other in up.iter().filter(|o| **o != s.name) {
                heard(&mut s.st, other, now, now);
            }
        }
    }

    /// One second; `wire` says whether a frame reaches a seat.
    fn beat_with(&mut self, mut wire: impl FnMut(&str, &str, &[u8]) -> bool) {
        self.now += 1;
        self.see();
        let mut out = Vec::new();
        for s in self.seats.iter_mut().filter(|s| s.up) {
            // the note a deletion waits for
            s.st.check_settle(true);
            s.st.ext_tick(self.now);
            if !s.slow_disk {
                s.st.finish_book_writes();
            }
            s.st.ext_send(self.now);
            if !s.slow_disk {
                s.st.finish_book_writes();
            }
            let sent = s.st.ext.sent.replace(Vec::new()).expect("a test wire");
            assert!(sent.len() <= FRAMES_PER_BEAT, "{} sent {}", s.name, sent.len());
            out.extend(sent.into_iter().map(|f| (s.name.clone(), f)));
        }
        for (from, f) in &out {
            for s in self.seats.iter_mut().filter(|s| s.up && s.name != *from) {
                if wire(from, &s.name, f) {
                    s.st.cmd_net_ext_frame(from, f).expect("acks");
                }
            }
        }
        self.log.extend(out);
    }

    fn run(&mut self, secs: u64) {
        for _ in 0..secs {
            self.beat_with(|_, _, _| true);
        }
    }

    /// Time passes with nobody sending: only the clock and the sweeps.
    fn skip(&mut self, secs: u64) {
        self.now += secs;
        self.run(3);
    }

    fn rid(&self) -> String {
        self.b.republic_id.clone()
    }

    fn sign(&self, seat: &str, bytes: &[u8]) -> String {
        identity_sign(self.b.key(seat), bytes)
    }

    fn request(&self, idem: &str, text: &str) -> Request {
        let (rid, key) = (self.rid(), self.key.id().to_string());
        let salt = self.key.request_salt(&rid, idem);
        let text = Some(ExtText(text.to_string()));
        let id = request_id(&rid, &key, idem, None, &salt, &content_digest(text.as_ref(), None, &[]));
        let key_sig = self.key.sign_request(&rid, &id);
        Request { id, key, gen: 1, idem: ExtText(idem.to_string()), about: None, salt, text, json: None, files: vec![], key_sig }
    }

    fn intake(&self, id: &str, via: &str, at: u64, epoch: u32) -> ExtRecord {
        let mut i = Intake { request: id.to_string(), via: via.to_string(), at, epoch, sig: String::new() };
        i.sig = self.sign(via, &i.signed_bytes(&self.rid()));
        ExtRecord::Intake(i)
    }

    fn cancel(&self, id: &str, via: &str) -> ExtRecord {
        let mut c = Cancel {
            request: id.to_string(),
            key: self.key.id().to_string(),
            gen: 1,
            key_sig: self.key.sign_cancel(&self.rid(), id),
            via: via.to_string(),
            at: self.now,
            sig: String::new(),
        };
        c.sig = self.sign(via, &c.signed_bytes(&self.rid()));
        ExtRecord::Cancel(c)
    }

    fn content(&self, id: &str, by: &str, n: usize, text: &str) -> Content {
        let salt = format!("{n:064x}");
        let text = Some(ExtText(text.to_string()));
        let version = version_id(&self.rid(), id, Role::Answer, &salt, &content_digest(text.as_ref(), None, &[]));
        let mut c = Content {
            version,
            request: id.to_string(),
            role: Role::Answer,
            salt,
            text,
            json: None,
            files: vec![],
            by: by.to_string(),
            at: self.now,
            sig: String::new(),
        };
        c.sig = self.sign(by, &c.signed_bytes(&self.rid()));
        c
    }

    fn signed_mark(&self, id: &str, by: &str, n: u64, ack: bool, closed: Option<Closed>) -> ExtRecord {
        let mut m = Mark {
            request: id.to_string(),
            by: by.to_string(),
            n,
            stored: true,
            ack,
            closed,
            released: vec![],
            sig: String::new(),
        };
        m.sig = self.sign(by, &m.signed_bytes(&self.rid()));
        ExtRecord::Mark(m)
    }

    /// A request taken in at `via`; its id.
    fn submit(&mut self, via: &str, idem: &str, text: &str) -> String {
        let r = self.request(idem, text);
        let (id, epoch) = (r.id.clone(), self.st(via).consulate_mode().rev);
        let intake = self.intake(&id, via, self.now, epoch);
        self.st(via).ext_put_local(vec![ExtRecord::Request(r), intake]).expect("taken in");
        id
    }

    /// Records as `from` would send them, straight to `to`.
    fn send(&mut self, from: &str, to: &str, records: &[ExtRecord]) {
        let rid = self.rid();
        for r in records {
            let hash = hash_of(&r.hash(&rid));
            for f in record_frames(BOOK, hash, &r.to_bytes()).expect("fits") {
                self.st(to).cmd_net_ext_frame(from, &f).expect("acks");
            }
        }
    }

    /// A block every seat that is up appends, signed by as many of them as it
    /// takes.
    fn commit(&mut self, payload: Value) -> u64 {
        self.next += 1;
        let m = self.seats[0].st.threshold();
        let names: Vec<String> = self.seats.iter().filter(|s| s.up).map(|s| s.name.clone()).collect();
        assert!(names.len() >= m, "no block without its signers");
        let signers: Vec<&str> = names.iter().take(m).map(String::as_str).collect();
        let block = self.b.commit(applied(self.next, payload), &signers);
        for s in self.seats.iter_mut().filter(|s| s.up) {
            s.st.receive_block(block.clone());
            assert_eq!(s.st.chain.head.as_ref().map(|h| h.height), Some(block.height), "{} follows", s.name);
        }
        self.next
    }

    /// Every seat shows every other its head.
    fn finalize(&mut self) {
        let top = self.b.blocks.last().expect("a head").clone();
        let hash = self.seats[0].st.chain.head.as_ref().expect("a head").hash.clone();
        let names: Vec<String> = self.seats.iter().map(|s| s.name.clone()).collect();
        for s in &mut self.seats {
            for from in names.iter().filter(|n| **n != s.name) {
                self.next += 1;
                let sample = HeightHash { height: top.height, hash: hash.clone() };
                wire(&mut s.st, from, 1_000 + self.next, WorkspaceEvent::chain_request(top.height + 1, vec![sample]));
            }
            assert!(s.st.is_final(top.height), "{} sees it final", s.name);
        }
    }

    fn same_rows(&mut self) -> bool {
        let rows: Vec<_> = self.seats.iter().filter_map(|s| s.st.ext.open.as_ref()).map(|o| o.shelf.rows()).collect();
        rows.windows(2).all(|w| w[0] == w[1])
    }

    /// The seat starts again with an empty store, as after a restore.
    fn lose_store(&mut self, name: &str) {
        let st = self.st(name);
        st.ext.open = None;
        st.active.as_ref().expect("active").handle.reset_ext_blocking(BOOK).expect("reset");
    }

    fn restart(&mut self, name: &str) {
        self.st(name).ext.open = None;
    }

    fn frames_of(&self, name: &str) -> (usize, usize) {
        let sent = self.log.iter().filter(|(from, _)| from == name);
        sent.fold((0, 0), |(n, bytes), (_, f)| (n + 1, bytes + f.len()))
    }

    fn wants_of(&self, name: &str) -> usize {
        let of = self.log.iter().filter(|(from, _)| from == name);
        of.filter(|(_, f)| matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Want(_)))).count()
    }
}

fn answer(w: &World, id: &str, version: &str) -> Value {
    json!({ "op": "answer", "request": id, "key": w.key.id(), "version": version })
}

fn discard(w: &World, id: &str) -> Value {
    json!({ "op": "discard", "request": id, "key": w.key.id() })
}

fn mode(rev: u32, value: &str, off_rev: u32) -> Value {
    json!({ "op": "mode", "rev": rev, "value": value, "off_rev": off_rev })
}

const ABC: [&str; 3] = ["a", "b", "c"];

// --- replication -------------------------------------------------------------

#[test]
fn a_request_reaches_every_seat_and_each_marks_it() {
    let mut w = World::new(&ABC);
    let text = "x".repeat(60_000);
    let id = w.submit("a", "one", &text);
    w.run(6);
    assert!(w.same_rows());
    for name in ABC {
        for by in ABC {
            assert!(w.mark(name, &id, by).expect("a mark").stored, "{by} at {name}");
        }
        let o = w.open(name);
        let hash = o.shelf.root(&hash_of(&id)).and_then(|e| e.records().next()).expect("the request").hash;
        assert_eq!(o.shelf.meters(), o.shelf.recount());
        let i = w.at(name);
        let st = &w.seats[i].st;
        let bytes = st.ext_bytes(st.ext.open.as_ref().expect("open"), &hash).expect("the file");
        assert_eq!(bytes, ExtRecord::Request(w.request("one", &text)).to_bytes(), "{name}");
    }
    let quiet = w.log.len();
    w.run(120);
    assert_eq!(w.log.len(), quiet, "nothing more to say");
}

#[test]
fn an_offline_seat_catches_up() {
    let mut w = World::new(&ABC);
    let i = w.at("c");
    w.seats[i].up = false;
    let ids: Vec<String> = (0..20).map(|n| w.submit(["a", "b"][n % 2], &format!("r{n}"), &"y".repeat(5_000))).collect();
    let c = w.content(&ids[0], "a", 1, "an answer");
    w.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    w.run(30);
    w.seats[i].up = true;
    w.restart("c");
    w.run(130);
    assert!(w.same_rows(), "c holds what a and b hold");
    for id in &ids {
        assert!(w.mark("a", id, "c").is_some(), "c says so");
    }
}

/// One frame in four is lost; summaries repair it.
#[test]
fn lost_frames_are_repaired() {
    let mut w = World::new(&ABC);
    let mut n = 0u32;
    for r in 0..6 {
        w.submit("a", &format!("r{r}"), &"z".repeat(40_000));
    }
    let mut took = 0;
    while took < 60 || !w.same_rows() {
        assert!(took < 12 * SUMMARY_SECS, "not repaired");
        took += 1;
        w.beat_with(|_, _, _| {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            n >> 16 & 3 != 0
        });
    }
}

/// The elected holder answers a want with nothing, half, or junk: another
/// one steps in.
#[test]
fn a_holder_that_holds_back_is_replaced() {
    for (label, keep) in [("nothing", 0), ("half", 1), ("junk", 2)] {
        let mut w = World::new(&["a", "b", "c", "d"]);
        let i = w.at("d");
        w.seats[i].up = false;
        for r in 0..8 {
            w.submit("a", &format!("r{r}"), &"z".repeat(50_000));
        }
        w.run(30);
        w.seats[i].up = true;
        w.restart("d");
        let c = w.at("c");
        for _ in 0..240 {
            // c is the hostile one: its own frames never arrive as built
            let mut parts = Vec::new();
            w.beat_with(|from, _, f| {
                if from != "c" {
                    return true;
                }
                parts.push(f.to_vec());
                false
            });
            for f in parts {
                let sent = match ExtFrame::from_frame(&f) {
                    Ok(ExtFrame::Part(mut p)) if keep == 2 => {
                        p.bytes.iter_mut().for_each(|b| *b = 0);
                        Some(ExtFrame::Part(p).to_frame())
                    }
                    Ok(ExtFrame::Part(p)) if keep == 1 && p.index == 0 && p.total > 1 => Some(f),
                    Ok(ExtFrame::Part(_)) => None,
                    _ => Some(f),
                };
                for s in w.seats.iter_mut().filter(|s| s.name != "c") {
                    if let Some(f) = &sent {
                        s.st.cmd_net_ext_frame("c", f).expect("acks");
                    }
                }
            }
        }
        assert!(w.seats[c].up);
        let (a, d) = (w.open("a").shelf.roots().count(), w.open("d").shelf.roots().count());
        assert_eq!((a, d), (8, 8), "{label}");
    }
}

/// Two seats that agree with everybody still have to hear it.
#[test]
fn a_seat_that_missed_the_first_listings_catches_up_soon() {
    let mut w = World::cold(&ABC);
    let i = w.at("c");
    w.seats[i].up = false;
    w.run(5);
    assert!(!w.st("a").ext_synced(), "one other seat is not enough");
    w.seats[i].up = true;
    w.run(70);
    let i = w.at("b");
    w.seats[i].up = false;
    w.lose_store("c");
    w.run(3);
    w.seats[i].up = true;
    w.run(130);
    for name in ABC {
        assert!(w.st(name).ext_synced(), "{name}");
    }
    w.log.clear();
    w.run(800);
    assert!(w.log.len() <= 3, "then it is quiet: {}", w.log.len());
}

#[test]
fn a_summary_number_grows_across_a_restart() {
    let mut w = World::new(&ABC);
    let gen = |w: &mut World| w.open("a").shelf.meta.gen;
    let first = gen(&mut w);
    assert!(first >= T0, "unix seconds");
    // the clock went back while it was down
    w.restart("a");
    w.now -= 5_000;
    w.run(3);
    let again = gen(&mut w);
    assert!(again > first && again <= first + 2 && again % 2 == 0, "even: caught up: {again}");
    let id = w.submit("b", "one", "text");
    w.run(5);
    assert!(w.mark("b", &id, "a").is_some(), "and its frames count");
}

// --- hostile seats -----------------------------------------------------------

#[test]
fn a_forged_request_is_dropped() {
    let mut w = World::new(&ABC);
    let good = w.request("one", "text");
    let id = good.id.clone();
    let intake = w.intake(&id, "c", w.now, 0);
    let stranger = ConsulateKey::draw_for(w.key.id()).expect("random");
    let mut wrong_key = good.clone();
    wrong_key.key_sig = stranger.sign_request(&w.rid(), &id);
    let mut other_text = good.clone();
    other_text.text = Some(ExtText("other".to_string()));
    for bad in [wrong_key, other_text] {
        w.send("c", "a", &[intake.clone(), ExtRecord::Request(bad)]);
        w.run(2);
        assert!(w.open("a").shelf.root(&hash_of(&id)).is_none());
    }
    // c speaks for b, and for nobody
    let mut lent = w.intake(&id, "c", w.now, 0);
    if let ExtRecord::Intake(i) = &mut lent {
        i.via = "b".to_string();
    }
    w.restart("a");
    w.run(1);
    w.send("c", "a", &[ExtRecord::Request(good.clone()), lent]);
    w.run(2);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_none(), "no seat took it in");
    w.send("c", "a", &[intake]);
    w.run(2);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_some(), "the real one");

    let mut cancel = w.cancel(&id, "c");
    if let ExtRecord::Cancel(c) = &mut cancel {
        c.key_sig = stranger.sign_cancel(&w.rid(), &id);
        let bytes = c.signed_bytes(&w.b.republic_id);
        c.sig = identity_sign(w.b.key("c"), &bytes);
    }
    let mut foreign_mark = w.signed_mark(&id, "c", 9, true, None);
    if let ExtRecord::Mark(m) = &mut foreign_mark {
        m.by = "b".to_string();
    }
    let mut foreign_text = w.content(&id, "c", 1, "answer");
    foreign_text.by = "b".to_string();
    let before = w.open("a").shelf.rows();
    w.send("c", "a", &[cancel, foreign_mark, ExtRecord::Content(foreign_text)]);
    assert_eq!(w.open("a").shelf.rows(), before, "none of it stays");
}

/// c takes in as many requests as it likes under a key it has seen.
#[test]
fn a_flooding_seat_is_bounded_per_key() {
    let mut w = World::new(&ABC);
    for n in 0..40 {
        let r = w.request(&format!("flood{n}"), "text");
        let i = w.intake(&r.id, "c", w.now, 0);
        w.send("c", "a", &[ExtRecord::Request(r), i]);
    }
    assert_eq!(w.open("a").shelf.roots().count(), 10, "twice the limit of 5");
    assert_eq!(w.open("a").waiting.list.len(), 0, "a refused one does not wait");
    let id = w.submit("b", "honest", "text");
    w.run(3);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_some(), "b keeps its own room");
    // versions: eight per seat and request
    let many: Vec<ExtRecord> = (0..20).map(|n| ExtRecord::Content(w.content(&id, "c", n, "v"))).collect();
    w.send("c", "a", &many);
    let versions = |w: &mut World, by: &str| {
        let e = w.open("a").shelf.root(&hash_of(&id)).expect("held");
        e.records().filter(|h| matches!(&h.rec, ExtRecord::Content(c) if c.by == by)).count()
    };
    assert_eq!(versions(&mut w, "c"), 8);
    let mine = w.content(&id, "b", 1, "honest");
    w.send("b", "a", &[ExtRecord::Content(mine)]);
    assert_eq!(versions(&mut w, "b"), 1);
    let o = w.open("a");
    assert_eq!(o.shelf.meters(), o.shelf.recount());
    let [kept, counted] = o.shelf.open_counts();
    assert_eq!(kept, counted);
}

/// Many keys, no limit: the room itself is shared.
#[test]
fn a_flooding_seat_leaves_room_in_the_store() {
    let w = World::cold(&ABC);
    let mut shelf = Store::new(&w.rid());
    let fill = |shelf: &mut Store, via: &str| {
        let template = w.request("i", "t");
        let mut taken = 0u64;
        loop {
            let mut r = template.clone();
            r.id = hex::encode(shelf_id(via, taken));
            if shelf.open_root(ExtRecord::Request(r), via, "k", 3, false).is_err() {
                return taken;
            }
            taken += 1;
        }
    };
    let (c, b, a) = (fill(&mut shelf, "c"), fill(&mut shelf, "b"), fill(&mut shelf, "a"));
    assert!(c <= ROOTS_MAX / 2 && b >= c / 2 - 1 && a >= b / 2 - 1, "{c} {b} {a}");
    assert!(shelf.total().index <= INDEX_MAX);
    assert_eq!(shelf.meters(), shelf.recount());
    let step = shelf.step().expect("serialises").build();
    assert!(u64::try_from(step.index.body.len()).expect("fits") <= INDEX_MAX, "the estimate covers the bytes");
    // disk: one seat's share ends at half
    let mut shelf = Store::new(&w.rid());
    let text = "x".repeat(65_000);
    let mut n = 0;
    while shelf.load_of("c").disk < 200 * 1024 * 1024 {
        let mut r = w.request("i", &text);
        r.id = hex::encode(shelf_id("c", n));
        if shelf.open_root(ExtRecord::Request(r), "c", "k", 3, false).is_err() {
            break;
        }
        // written: the memory is free again
        drop(shelf.step().expect("serialises"));
        shelf.stepped(true);
        n += 1;
    }
    let half = 64 * 1024 * 1024;
    let used = shelf.load_of("c").disk;
    assert!(used <= half && used > half - 100_000, "half of one key's room: {used}");
}

/// The place of a seat's mark is paid for when its root opens: at its longest,
/// with the longest name.
#[test]
fn a_full_store_takes_the_mark_of_every_seat() {
    for long in ["n".repeat(64), "ü".repeat(64), "\"".repeat(64)] {
        let mut w = World::new(&["a", "b", &long]);
        let id = w.submit("a", "one", "text");
        w.run(5);
        let mut r = w.request("i", "t");
        let shelf = &mut w.open("a").shelf;
        let mut n = 0;
        loop {
            r.id = hex::encode(shelf_id("f", n));
            if shelf.open_root(ExtRecord::Request(r.clone()), &format!("f{}", n % 40), "k", 3, false).is_err() {
                break;
            }
            n += 1;
        }
        loop {
            let c = Confirm {
                target: id.clone(), version: format!("{n:064x}"), key: r.key.clone(), gen: 1, key_sig: "0".repeat(128),
                via: format!("g{n}"), at: T0, sig: "0".repeat(128),
            };
            if shelf.put(ExtRecord::Confirm(c), false).is_err() {
                break;
            }
            n += 1;
        }
        for by in ["b", &long] {
            let mut m = Mark {
                request: id.clone(), by: by.to_string(), n: u64::MAX, stored: true, ack: false,
                closed: Some(Closed { kind: ClosedKind::Withdrawn, at: w.now }), released: vec!["ab".repeat(32)], sig: String::new(),
            };
            m.sig = w.sign(by, &m.signed_bytes(&w.rid()));
            w.send(by, "a", &[ExtRecord::Mark(m.clone())]);
            assert_eq!(w.mark("a", &id, by), Some(m));
        }
    }
}

fn shelf_id(via: &str, n: u64) -> Hash {
    let mut h = [0u8; 32];
    h[0] = via.as_bytes()[0];
    h[1..9].copy_from_slice(&n.to_be_bytes());
    h
}

/// Records nobody can judge yet stay few, and one seat cannot push out
/// another's.
#[test]
fn what_waits_is_bounded() {
    let mut w = World::new(&ABC);
    let honest = w.request("later", "text");
    w.send("b", "a", &[ExtRecord::Request(honest.clone())]);
    for n in 0..200 {
        let m = w.signed_mark(&format!("{n:064x}"), "c", 1, false, None);
        w.send("c", "a", &[m]);
    }
    assert_eq!(w.open("a").waiting.list.len(), Waiting::ALL);
    let intake = w.intake(&honest.id, "b", w.now, 0);
    w.send("b", "a", &[intake]);
    assert!(w.open("a").shelf.root(&hash_of(&honest.id)).is_some(), "b's still waited");
    w.run(1);
    w.skip(Waiting::SECS);
    assert_eq!(w.open("a").waiting.list.len(), 0);
}

#[test]
fn a_replay_changes_nothing() {
    let mut w = World::new(&ABC);
    w.submit("a", "one", "text");
    w.run(10);
    let log = std::mem::take(&mut w.log);
    let rows = w.open("a").shelf.rows();
    for _ in 0..3 {
        for (from, f) in log.iter().filter(|(from, _)| from != "a") {
            w.st("a").cmd_net_ext_frame(from, f).expect("acks");
        }
    }
    let id = hex::encode(rows.keys().next().expect("one"));
    let n = w.mark("a", &id, "a").expect("a mark").n;
    let older = w.signed_mark(&id, "a", n - 1, false, None);
    w.send("c", "a", &[older]);
    assert_eq!(w.open("a").shelf.rows(), rows);
    assert!(!w.open("a").shelf.dirty(), "nothing to write");
    w.run(20);
    let (frames, _) = w.frames_of("a");
    assert!(frames <= 2, "a answers {frames} times");
}

/// Listings of requests that do not exist, new ones every time.
#[test]
fn false_listings_cost_a_bounded_number_of_wants() {
    let mut w = World::new(&ABC);
    w.log.clear();
    for n in 0..1_800u64 {
        w.beat_with(|_, _, _| true);
        if n % 10 == 0 {
            let row = |i: u64| (shelf_id("z", n * 1_000 + i), [1u8; 16]);
            let rows: BTreeMap<Hash, RowDigest> = (0..900).map(row).collect();
            for f in summary_frames(BOOK, w.now * 2, &rows).expect("fits") {
                w.st("a").cmd_net_ext_frame("c", &f).expect("acks");
            }
        }
    }
    let wants = u64::try_from(w.wants_of("a")).expect("small");
    assert!(wants > 10 && wants <= WANTS_PER_HOUR + WANTS_PER_HOUR / 2, "{wants} in half an hour");
    let (frames, _) = w.frames_of("a");
    assert!(frames < 150, "{frames} frames");
}

/// A seat that claims to hold nothing, over and over.
#[test]
fn a_greedy_asker_is_served_a_bounded_amount() {
    let mut w = World::new(&["a", "b"]);
    let mut ids = BTreeSet::new();
    for n in 0..9 {
        ids.insert(hash_of(&w.submit("a", &format!("r{n}"), &"g".repeat(65_000))));
    }
    w.run(40);
    let i = w.at("b");
    w.seats[i].up = false;
    w.log.clear();
    for n in 0..2_400u64 {
        w.beat_with(|_, _, _| true);
        if n % 5 == 0 {
            let f = want_frame(BOOK, &ids, &BTreeSet::new()).expect("fits");
            w.st("a").cmd_net_ext_frame("b", &f).expect("acks");
            assert!(w.open("a").sync.queued_for("b") <= 9);
        }
    }
    let served = w.frames_of("a").1;
    let store = w.open("a").shelf.total().disk;
    // the allowance at once, and what came back since
    let cap = usize::try_from((SERVE_BYTES + store) * (3_600 + 2_400) / 3_600).expect("fits");
    assert!(served > cap / 2 && served <= cap + cap / 20, "{served} of {cap}");
}

/// Relays that refuse frames slow the store down; it speeds up again.
#[test]
fn refused_frames_slow_the_store_down() {
    let mut w = World::new(&ABC);
    let of = |w: &mut World, secs: u64| {
        w.log.clear();
        w.run(secs);
        w.frames_of("a").0
    };
    for n in 0..9 {
        w.submit("a", &format!("r{n}"), &"g".repeat(65_000));
    }
    assert_eq!(of(&mut w, 1), 8);
    w.st("a").ext.failed = 3;
    assert_eq!(of(&mut w, 5), 0, "a pause");
    assert_eq!(of(&mut w, 9), 9, "one a beat");
    assert!(of(&mut w, 10) > 10);
    w.run(100);
    assert!(w.same_rows());
    assert_eq!(w.open("a").pace, FRAMES_PER_BEAT);
}

/// What no relay took is told again a minute after they are back.
#[test]
fn a_request_from_an_outage_is_not_left_to_the_next_summary() {
    let mut w = World::new(&ABC);
    w.run(200);
    for name in ABC {
        let due = w.st(name).ext_clock() + SUMMARY_SECS;
        w.open(name).summary_due = due;
    }
    let id = w.submit("a", "one", "text");
    for _ in 0..100 {
        w.log.clear();
        w.beat_with(|_, _, _| false);
        let lost = u64::try_from(w.frames_of("a").0).expect("fits");
        w.st("a").ext.failed += lost;
    }
    assert!(w.life("b", &id).is_none());
    w.run(75);
    assert!(w.life("b", &id).is_some() && w.life("c", &id).is_some());
}

/// While votes and blocks fight for the relays the store sends one frame in
/// five seconds, and never stops.
#[test]
fn the_store_yields_to_the_chain() {
    let mut w = World::new(&ABC);
    let of = |w: &mut World, secs: u64| {
        w.log.clear();
        w.run(secs);
        w.frames_of("a").0
    };
    for n in 0..9 {
        w.submit("a", &format!("r{n}"), &"g".repeat(65_000));
    }
    assert_eq!(of(&mut w, 1), 8);
    w.st("a").ext.congested = true;
    assert_eq!(of(&mut w, 4), 0);
    assert_eq!(of(&mut w, 50), 10, "one in five seconds");
    w.st("a").ext.congested = false;
    assert!(of(&mut w, 2) > 8, "full speed again");
    w.run(100);
    assert!(w.same_rows());
}

/// A client waits for the other seats' marks: they pass the own new records
/// that wait, but never all of them.
#[test]
fn marks_go_before_own_records_but_not_all() {
    let mut w = World::new(&ABC);
    for n in 0..6 {
        w.submit("b", &format!("own{n}"), "text");
    }
    for n in 0..9 {
        let r = w.request(&format!("r{n}"), "text");
        let intake = w.intake(&r.id, "a", w.now, 0);
        w.send("a", "b", &[ExtRecord::Request(r), intake]);
    }
    w.log.clear();
    w.run(6);
    let sent = w.log.iter().filter(|(from, _)| from == "b").filter_map(|(_, f)| match ExtFrame::from_frame(f) {
        Ok(ExtFrame::Part(p)) => ExtRecord::read(&p.bytes).ok(),
        _ => None,
    });
    let order: String = sent.map(|r| if matches!(r, ExtRecord::Mark(_)) { 'm' } else { 'o' }).collect();
    // a request, its intake and this seat's mark on it, thrice marks between
    assert!(order.starts_with("mmmommmommmmoomoom"), "{order}");
    assert_eq!(order.matches('o').count(), 12, "{order}");
}

#[test]
fn a_frame_flood_is_cut_off() {
    let mut w = World::new(&ABC);
    let f = |n: u64| {
        let part = molt_net::ext_frames::RecordPart {
            book: BOOK,
            hash: shelf_id("p", n),
            index: 0,
            total: 8,
            bytes: vec![7; PART_LEN],
        };
        ExtFrame::Part(part).to_frame()
    };
    for n in 0..5_000 {
        w.st("a").cmd_net_ext_frame("c", &f(n)).expect("acks");
    }
    let now = w.now;
    let o = w.open("a");
    assert!(o.frames.bytes() <= molt_net::ext_frames::SENDER_BYTES_MAX, "held-back parts: {}", o.frames.bytes());
    assert!(!o.sync.admits("c", now));
    assert!(o.sync.admits("b", now), "b is not c");
    w.run(1);
    const { assert!(FRAMES_BURST > 256, "a full catch-up beat of every seat passes") };
    let id = w.submit("b", "one", "text");
    w.run(3);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_some());
}

/// A stranger and this seat itself are nobody to take a frame from.
#[test]
fn only_a_peer_is_heard() {
    let mut w = World::new(&ABC);
    let r = w.request("one", "text");
    let i = w.intake(&r.id, "b", w.now, 0);
    for from in ["a", "x"] {
        w.send(from, "a", &[ExtRecord::Request(r.clone()), i.clone()]);
        assert_eq!(w.open("a").shelf.roots().count(), 0, "{from}");
    }
}

/// c adds an intake with a false time and an old epoch to b's request.
#[test]
fn a_false_intake_neither_closes_nor_reopens() {
    let mut w = World::new(&ABC);
    w.commit(mode(1, "off", 1));
    w.commit(mode(2, "on", 1));
    w.run(2);
    let id = w.submit("b", "one", "text");
    w.run(3);
    let early = w.intake(&id, "c", 0, 0);
    w.send("c", "a", &[early]);
    w.run(65);
    assert_eq!(w.closed("a", &id), None, "b's intake keeps it open");
    w.commit(mode(3, "off", 3));
    w.commit(mode(4, "on", 3));
    let late = w.intake(&id, "c", w.now, 4);
    w.send("c", "a", std::slice::from_ref(&late));
    w.run(2);
    assert_eq!(w.closed("a", &id).map(|c| c.kind), Some(ClosedKind::Off));
    w.send("c", "a", &[late]);
    w.run(65);
    assert_eq!(w.closed("a", &id).map(|c| c.kind), Some(ClosedKind::Off), "it stays closed");
    // nor from a seat that has not vouched for it yet
    let first = w.intake(&id, "a", w.now, 4);
    w.send("a", "c", std::slice::from_ref(&first));
    w.send("a", "b", &[first]);
    w.run(65);
    for name in ["b", "c"] {
        assert_eq!(w.closed(name, &id).map(|c| c.kind), Some(ClosedKind::Off), "{name}");
    }
}

// --- a seat that starts over -------------------------------------------------

#[test]
fn an_empty_store_neither_signs_nor_acks() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    let c = w.content(&id, "a", 1, "answer");
    let vote = answer(&w, &id, &c.version);
    w.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    w.run(6);
    assert_eq!(w.st("c").ext_sign_blocker(&vote), None);
    w.lose_store("c");
    assert_eq!(w.st("c").ext_sign_blocker(&vote), Some(Why::StoreBehind));
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    // c hears new records, no listing yet
    w.beat_with(|_, _, _| true);
    w.log.clear();
    for _ in 0..30 {
        w.beat_with(|from, to, f| to != "c" && from != "c" || !matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Summary(_))));
        assert!(!w.st("c").ext_synced());
        assert_eq!(w.st("c").ext_sign_blocker(&vote), Some(Why::StoreBehind));
    }
    let spoke = w.log.iter().any(|(from, f)| from == "c" && matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_))));
    assert!(!spoke, "no mark");
    // caught up it refuses for the withdrawal, but its older signatures may
    // live until a later block is final
    w.run(200);
    assert!(w.st("c").ext_synced());
    assert_eq!(w.st("c").ext_sign_blocker(&vote), Some(Why::Withdrawing));
    // two of three acks are enough, so the request is closed by then
    assert!(!w.mark("c", &id, "c").expect("a mark").ack);
    assert_eq!(w.closed("a", &id).map(|c| c.kind), Some(ClosedKind::Withdrawn));
}

/// The withdrawal waits for the one seat that forgot what it signed.
#[test]
fn a_forgetful_seat_acks_after_a_final_block() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    w.lose_store("c");
    w.run(130);
    assert!(w.st("c").ext_synced());
    let i = w.at("b");
    w.seats[i].up = false;
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.run(130);
    assert!(w.mark("a", &id, "a").expect("a mark").ack);
    assert!(!w.mark("a", &id, "c").expect("a mark").ack);
    assert_eq!(w.closed("a", &id), None);
    w.seats[i].up = true;
    w.beat_with(|_, _, _| false);
    w.commit(json!({ "op": "key_revoke", "key": format!("{:016x}", 7) }));
    w.seats[i].up = false;
    w.run(3);
    assert!(!w.mark("c", &id, "c").expect("a mark").ack, "not final yet");
    w.finalize();
    w.run(65);
    assert!(w.mark("a", &id, "c").expect("a mark").ack);
    assert_eq!(w.closed("a", &id).map(|c| c.kind), Some(ClosedKind::Withdrawn));
}

#[test]
fn a_mark_counts_on_after_a_restore() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.st("c").note_released(&id, Some(&"ab".repeat(32)));
    w.run(10);
    let before = w.mark("a", &id, "c").expect("a mark");
    assert!(before.n >= 2 && before.ack && before.released.len() == 1);
    w.lose_store("c");
    w.run(130);
    let back = w.mark("c", &id, "c").expect("served back");
    assert!(back.n >= before.n && back.ack, "a promise stays: {back:?}");
    assert_eq!(back.released, before.released);
    w.st("c").note_released(&id, Some(&"cd".repeat(32)));
    w.run(5);
    let after = w.mark("a", &id, "c").expect("a mark");
    assert!(after.n > before.n && after.released.len() == 2, "peers take it: {after:?}");
}

/// An older own mark arrives late: what it says is kept all the same.
#[test]
fn an_own_mark_is_never_forgotten() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let n = w.mark("c", &id, "c").expect("a mark").n;
    let ack = w.signed_mark(&id, "c", n, true, None);
    w.send("a", "c", std::slice::from_ref(&ack));
    w.send("a", "b", &[ack]);
    w.run(3);
    let now = w.mark("c", &id, "c").expect("a mark");
    assert!(now.ack && now.n >= n, "{now:?}");
    assert_eq!(w.mark("b", &id, "c"), Some(now), "and the others read the same");
}

#[test]
fn a_damaged_index_starts_over() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let i = w.at("c");
    let index = w.seats[i].dir.join("consulate/index.state");
    for (label, how) in [("cut short", 40), ("changed", 0)] {
        w.restart("c");
        let mut bytes = std::fs::read(&index).expect("an index");
        let mid = bytes.len() / 2;
        if how == 0 {
            bytes[mid] ^= 1;
        } else {
            bytes.truncate(how);
        }
        std::fs::write(&index, &bytes).expect("damaged");
        w.beat_with(|_, _, _| false);
        assert!(!w.st("c").ext_synced(), "{label}");
        assert_eq!(w.open("c").shelf.roots().count(), 0, "{label}");
        w.run(130);
        assert!(w.st("c").ext_synced() && w.same_rows(), "{label}: caught up again");
        assert!(w.life("c", &id).expect("held").caught, "{label}");
    }
    // one that opens and does not parse
    w.restart("c");
    let index = ExtIndex { body: b"junk".to_vec(), ..ExtIndex::default() };
    let change = ExtChange { index, ..ExtChange::default() };
    w.st("c").active.as_ref().expect("active").handle.apply_ext_blocking(BOOK, change).expect("written");
    w.beat_with(|_, _, _| false);
    assert!(!w.st("c").ext_synced());
    w.run(130);
    assert!(w.st("c").ext_synced() && w.same_rows());
    // an intact index is simply read
    w.restart("c");
    w.beat_with(|_, _, _| false);
    assert!(w.st("c").ext_synced() && w.same_rows());
    // a request whose file is gone is asked for again
    w.restart("c");
    let bins = std::fs::read_dir(w.seats[i].dir.join("consulate")).expect("folder").filter_map(Result::ok);
    for f in bins.filter(|f| f.path().extension().is_some_and(|e| e == "bin")) {
        std::fs::remove_file(f.path()).expect("removed");
    }
    w.beat_with(|_, _, _| false);
    assert!(!w.st("c").ext_synced());
    w.run(130);
    assert!(w.st("c").ext_synced() && w.same_rows());
}

/// Nothing leaves this seat that a crash could make it forget.
#[test]
fn a_seat_that_cannot_write_says_and_takes_nothing() {
    let mut w = World::new(&ABC);
    let i = w.at("a");
    let store = w.seats[i].dir.join("consulate");
    std::fs::remove_dir_all(&store).expect("removed");
    std::fs::write(&store, b"in the way").expect("blocked");
    w.log.clear();
    let r = w.request("one", "text");
    let intake = w.intake(&r.id, "a", w.now, 0);
    let refused = w.st("a").ext_put_local(vec![ExtRecord::Request(r), intake]);
    assert_eq!(refused, Err(Why::NotWritten));
    w.submit("b", "two", "text");
    w.run(5);
    assert_eq!(w.frames_of("a"), (0, 0));
    std::fs::remove_file(&store).expect("out of the way");
    w.run(SUMMARY_SECS + 60);
    assert!(w.same_rows());
}

/// Nor does a seat that asks for it get it.
#[test]
fn a_seat_serves_only_what_is_on_its_disk() {
    let mut w = World::new(&ABC);
    let i = w.at("a");
    let store = w.seats[i].dir.join("consulate");
    std::fs::remove_dir_all(&store).expect("removed");
    std::fs::write(&store, b"in the way").expect("blocked");
    let id = hash_of(&w.submit("b", "one", "text"));
    w.run(5);
    assert!(w.open("a").shelf.root(&id).is_some(), "in memory");
    w.log.clear();
    let ask = want_frame(BOOK, &BTreeSet::from([id]), &BTreeSet::new()).expect("fits");
    w.st("a").cmd_net_ext_frame("c", &ask).expect("acks");
    w.run(30);
    assert_eq!(w.frames_of("a"), (0, 0));
    std::fs::remove_file(&store).expect("out of the way");
    w.run(5);
    let parts = w.log.iter().filter(|(from, f)| from == "a" && matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_))));
    assert!(parts.count() >= 2, "the request and its intake, once they are");
}

/// Nor does it keep the rest of its request from an asker.
#[test]
fn a_record_that_waits_for_the_disk_holds_up_no_other() {
    let (root, fresh, stored) = ([1; 32], [2; 32], [3; 32]);
    let mut sync = super::sync::Sync::default();
    sync.queue("c", root, vec![fresh, stored], T0, "a", &["a".to_string()]);
    assert_eq!(sync.next_serve(T0, |h| *h == fresh), Some(stored));
    assert!(sync.served(&stored, None, (1, 1), T0));
    assert_eq!(sync.next_serve(T0, |h| *h == fresh), None);
    assert_eq!(sync.next_serve(T0, |_| false), Some(fresh));
}

// --- closing and deleting ----------------------------------------------------

#[test]
fn a_deleted_request_is_not_revived() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "text");
    w.run(6);
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.run(6);
    // c sleeps through the deletion
    let i = w.at("c");
    w.seats[i].up = false;
    let at = w.closed("a", &id).expect("closed").at;
    w.skip(RETENTION + 10);
    let o = w.open("a");
    let tomb = o.shelf.tomb(&hash_of(&id)).expect("a tombstone").clone();
    assert_eq!((tomb.kind, tomb.closed_at), (ClosedKind::Withdrawn, at));
    assert_eq!(tomb.retry, super::consulate::retry_hash(w.key.id(), "one"));
    let folder = w.seats[0].dir.join("consulate");
    let bins = || std::fs::read_dir(&folder).expect("folder").filter_map(Result::ok).filter(|f| f.path().extension().is_some_and(|e| e == "bin")).count();
    assert_eq!(bins(), 0, "the file is gone");
    let (r, intake) = (w.request("one", "text"), w.intake(&id, "c", w.now, 0));
    w.send("c", "a", &[ExtRecord::Request(r), intake]);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_none());
    w.run(3);
    w.restart("a");
    w.seats[i].up = true;
    w.run(130);
    for name in ABC {
        assert!(w.open(name).shelf.root(&hash_of(&id)).is_none(), "{name}");
        assert!(w.open(name).shelf.tomb(&hash_of(&id)).is_some(), "{name}");
    }
    let o = w.open("a");
    assert_eq!(o.shelf.total(), Load::default());
    assert_eq!(o.shelf.meters(), o.shelf.recount());
}

#[test]
fn a_flood_of_tombstones_displaces_its_own() {
    let mut shelf = Store::new("rid");
    let tomb = |owner: &str, n: u64| {
        let t = Tomb {
            id: hex::encode(shelf_id(owner, n)),
            owner: owner.to_string(),
            retry: String::new(),
            kind: ClosedKind::Off,
            group: "k".to_string(),
            closed_at: n,
            deleted_at: n,
        };
        (shelf_id(owner, n), t)
    };
    let w = World::cold(&["a", "b"]);
    let mut bury = |owner: &str, n: u64| {
        let (id, t) = tomb(owner, n);
        let mut r = w.request("i", "t");
        r.id = t.id.clone();
        shelf.open_root(ExtRecord::Request(r), owner, "k", 2, false).expect("room");
        shelf.bury(&id, t);
    };
    bury("b", 0);
    let max = u64::try_from(TOMBS_MAX).expect("fits");
    for n in 1..=max + 5 {
        bury("c", n);
    }
    assert!(shelf.tomb(&shelf_id("b", 0)).is_some(), "the oldest of all, but not of the flood");
    assert!(shelf.tomb(&shelf_id("c", 1)).is_none());
    assert!(shelf.tomb(&shelf_id("c", max + 5)).is_some());
}

#[test]
fn off_and_a_revoked_key_close_what_is_open() {
    let mut w = World::new(&ABC);
    let old = w.submit("a", "one", "text");
    w.run(5);
    w.commit(mode(1, "off", 1));
    w.run(2);
    for name in ABC {
        assert_eq!(w.closed(name, &old).map(|c| c.kind), Some(ClosedKind::Off), "{name}");
    }
    w.commit(mode(2, "on", 1));
    let new = w.submit("b", "two", "text");
    w.run(65);
    assert_eq!(w.closed("a", &old).map(|c| c.kind), Some(ClosedKind::Off), "on again changes nothing");
    assert_eq!(w.closed("a", &new), None);
    let c = w.content(&old, "b", 1, "late");
    let vote = answer(&w, &old, &c.version);
    w.send("b", "a", &[ExtRecord::Content(c)]);
    assert_eq!(w.st("a").ext_sign_blocker(&vote), Some(Why::RequestClosed));
    w.commit(json!({ "op": "key_revoke", "key": w.key.id() }));
    w.run(2);
    assert_eq!(w.closed("a", &new).map(|c| c.kind), Some(ClosedKind::Revoked));
    // nothing more comes in under it
    let r = w.request("three", "text");
    let intake = w.intake(&r.id, "c", w.now, 2);
    let id = r.id.clone();
    w.send("c", "a", &[ExtRecord::Request(r), intake]);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_none());
    // a cancel under it cannot get another key's request refused
    let other = format!("{:064x}", 5);
    let cancel = w.cancel(&other, "c");
    w.send("c", "a", &[cancel]);
    assert!(!w.open("a").refused.contains_key(&hash_of(&other)));
    assert!(w.open("a").refused.contains_key(&hash_of(&id)), "its own is not asked for again");
    // and what is there goes without waiting for a release
    w.skip(RETENTION + 10);
    assert_eq!(w.open("a").shelf.roots().count(), 0);
}

/// A decision not let out yet outlives the retention, a pause included; an
/// `off` ends the wait.
#[test]
fn a_decision_waits_for_its_release() {
    let mut w = World::new(&ABC);
    let (one, two, three) = (w.submit("a", "one", "t"), w.submit("a", "two", "t"), w.submit("a", "three", "t"));
    let c = w.content(&one, "a", 1, "answer");
    let version = c.version.clone();
    w.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    w.run(6);
    w.commit(answer(&w, &one, &version));
    w.commit(discard(&w, &two));
    w.commit(answer(&w, &three, &version));
    w.commit(mode(1, "paused", 0));
    w.run(3);
    assert_eq!(w.closed("a", &one).map(|c| c.kind), Some(ClosedKind::Answer));
    assert_eq!(w.closed("a", &two).map(|c| c.kind), Some(ClosedKind::Discard));
    w.skip(RETENTION + 100);
    assert_eq!(w.open("a").shelf.roots().count(), 3, "held back");
    w.st("a").note_released(&one, Some(&version));
    w.st("a").note_released(&two, None);
    w.run(2);
    assert_eq!(w.open("a").shelf.roots().count(), 3, "the time runs from the release");
    w.skip(RETENTION + 10);
    assert_eq!(w.open("a").shelf.roots().map(|(id, _)| *id).collect::<Vec<_>>(), [hash_of(&three)]);
    w.commit(mode(2, "off", 2));
    w.run(2);
    assert_eq!(w.open("a").shelf.roots().count(), 0, "off waits for nothing");
}

/// The deciding block goes with its branch: the request is open again.
#[test]
fn a_displaced_decision_reopens() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "t");
    w.run(6);
    let without = w.b.clone();
    w.commit(discard(&w, &id));
    w.run(2);
    assert!(w.closed("a", &id).is_some());
    w.st("a").adopt_chain(without.blocks.clone());
    w.run(2);
    assert_eq!(w.closed("a", &id), None);
    assert_eq!(w.mark("b", &id, "a").expect("a mark").closed, None, "and says so");
}

/// A decided request reaches a restored seat with the latest time the
/// others name; one false mark does not bring its end forward.
#[test]
fn a_late_seat_takes_the_latest_closing_time() {
    let mut w = World::new(&["a", "b", "c", "d"]);
    let id = w.submit("a", "one", "t");
    w.run(6);
    w.commit(mode(1, "off", 1));
    w.run(3);
    let real = w.closed("a", &id).expect("closed").at;
    w.lose_store("d");
    // only b's lie reaches d at first
    let n = w.mark("a", &id, "b").expect("a mark").n + 1;
    let lie = w.signed_mark(&id, "b", n, false, Some(Closed { kind: ClosedKind::Off, at: 1 }));
    w.send("b", "a", std::slice::from_ref(&lie));
    w.send("b", "c", &[lie]);
    w.now += 1_000;
    w.run(200);
    let at = w.closed("d", &id).expect("closed").at;
    assert_eq!(at, real);
    // b alone, holding back what the others say, is not believed
    w.lose_store("d");
    w.beat_with(|_, _, _| false);
    let (r, intake) = (w.request("one", "t"), w.intake(&id, "a", w.now, 0));
    let lie = w.signed_mark(&id, "b", n + 1_000, false, Some(Closed { kind: ClosedKind::Off, at: 1 }));
    w.send("b", "d", &[ExtRecord::Request(r), intake, lie]);
    for _ in 0..100 {
        w.beat_with(|_, _, _| false);
    }
    assert!(w.closed("d", &id).expect("closed").at > real);
}

/// A vote card on the request that this seat approved.
#[test]
fn a_seat_that_signed_does_not_ack() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "t");
    w.run(6);
    let c = w.content(&id, "b", 1, "answer");
    let vote = answer(&w, &id, &c.version);
    w.st("b").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    w.run(3);
    let st = w.st("b");
    st.proposals.insert(70, ProposalRecord::new(Surface::Consulate, vote, "b".into()));
    st.chain_sign_and_gossip_approval(70);
    assert!(st.approves(70));
    let cancel = w.cancel(&id, "c");
    w.st("c").ext_put_local(vec![cancel]).expect("kept");
    w.run(10);
    assert!(w.mark("a", &id, "c").expect("a mark").ack);
    assert!(!w.mark("a", &id, "b").expect("a mark").ack, "its signature may still seal");
    assert_eq!(w.st("b").sign_blocker(70).as_deref(), Some("consulate: withdrawal requested"));
}

/// Taking the vote back does not take the signature back: it seals until a
/// block at its height is final.
#[test]
fn a_signature_given_counts_until_its_height_is_final() {
    for how in ["open", "taken back", "declined", "closed"] {
        let mut w = World::new(&ABC);
        let id = w.submit("a", "one", "t");
        w.run(6);
        let vote = discard(&w, &id);
        let st = w.st("b");
        st.proposals.insert(70, ProposalRecord::new(Surface::Consulate, vote, "a".into()));
        st.chain_sign_and_gossip_approval(70);
        assert!(st.own_signature_stands(70));
        match how {
            "taken back" => drop(st.chain.own_approvals.remove(&70)),
            "declined" => drop(st.cmd_decline(ProposalId(70), None).expect("declined")),
            "closed" => st.proposals.get_mut(&70).expect("the card").state = ProposalState::Rejected,
            _ => {}
        }
        w.restart("b");
        // without a, the withdrawal needs b
        let i = w.at("a");
        w.seats[i].up = false;
        w.run(1);
        let cancel = w.cancel(&id, "c");
        w.st("c").ext_put_local(vec![cancel]).expect("kept");
        w.run(70);
        let ack = |w: &mut World| w.mark("b", &id, "b").expect("a mark").ack;
        assert!(!ack(&mut w), "{how}: it may still seal");
        w.seats[i].up = true;
        w.beat_with(|_, _, _| false);
        w.commit(json!({ "op": "key_revoke", "key": format!("{:016x}", 7) }));
        w.seats[i].up = false;
        w.run(65);
        assert!(!ack(&mut w), "{how}: that block may still go");
        w.finalize();
        w.run(65);
        assert!(ack(&mut w), "{how}: now it cannot");
        assert_eq!(w.closed("b", &id).map(|c| c.kind), Some(ClosedKind::Withdrawn), "{how}");
    }
}

/// The lock can make a seat sign for a request it does not hold yet.
#[test]
fn a_signature_given_before_the_request_came_counts_too() {
    let mut w = World::new(&ABC);
    let r = w.request("one", "t");
    let id = r.id.clone();
    let change = applied(70, discard(&w, &id));
    let height = w.b.blocks.last().expect("a head").height + 1;
    assert!(w.st("b").ext_note_signed(height, &change));
    w.restart("b");
    let (intake, cancel) = (w.intake(&id, "a", w.now, 0), w.cancel(&id, "a"));
    w.st("a").ext_put_local(vec![ExtRecord::Request(r), intake, cancel]).expect("kept");
    w.run(70);
    assert!(w.mark("b", &id, "a").expect("a mark").ack);
    assert!(!w.mark("b", &id, "b").expect("a mark").ack);
}

/// What cannot be remembered is not signed.
#[test]
fn no_signature_leaves_that_the_disk_forgets() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "t");
    w.run(6);
    let vote = discard(&w, &id);
    let dir = w.seats[w.at("b")].dir.join("consulate");
    std::fs::remove_dir_all(&dir).expect("gone");
    std::fs::write(&dir, b"").expect("a file in its place");
    let st = w.st("b");
    st.proposals.insert(70, ProposalRecord::new(Surface::Consulate, vote, "a".into()));
    st.chain_sign_and_gossip_approval(70);
    assert!(!st.own_signature_stands(70));
}

#[test]
fn a_shorter_retention_waits_until_it_is_final() {
    let mut w = World::new(&ABC);
    let id = w.submit("a", "one", "t");
    w.run(5);
    w.commit(mode(1, "off", 1));
    w.commit(mode(2, "on", 1));
    w.run(2);
    let limits = json!({ "open": 5, "bytes": 5_000_000, "per_min": 5, "per_hour": 20, "polls_per_min": 60 });
    w.commit(json!({ "op": "settings", "rev": 1, "limits": limits, "retention_secs": 3_600 }));
    w.skip(4_000);
    assert!(w.life("a", &id).is_some(), "the block may still be displaced");
    w.finalize();
    w.run(65);
    assert!(w.life("a", &id).is_none());
}

mod life_and_wake;
