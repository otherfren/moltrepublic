// SPDX-License-Identifier: GPL-3.0-or-later

//! From a client's call to the released result, over several instances.

use molt_core::consulate::client::{
    ExternalAnswer, ExternalAsk, ExternalCall, ExternalCode as Code, ExternalError, ExternalStatus as Status, IntakeState,
    QueueEntry, QueueKind, RequestResult, RequestStatus,
};
use molt_core::consulate::view::{Direction, ItemState, ItemView, ListQuery, ListView, Tile, Tiles};
use molt_core::consulate::KeyText;
use molt_core::{Command, GatedEffect, Reply};

use super::messages::send;
use super::*;
use crate::consulate::release::RELEASE_WAIT_SECS;

pub(super) type Door = Result<ExternalAnswer, ExternalError>;

fn x(t: &str) -> ExtText {
    ExtText(t.to_string())
}

fn submission(idem: &str, text: &str) -> ExternalAsk {
    ExternalAsk::Submit { idempotency_key: x(idem), text: Some(x(text)), json: None, about: None, files: Vec::new() }
}

fn refusal(r: Result<Reply, molt_core::MoltError>) -> String {
    r.expect_err("refused").to_string()
}

pub(super) fn code(d: Door) -> Code {
    d.expect_err("refused").code
}

impl World {
    /// Seats that hold the head everybody has, as `reporters` tell them.
    pub(super) fn heads(&mut self, reporters: &[&str]) {
        let top = self.b.blocks.last().expect("a head").height;
        let hash = self.seats[0].st.chain.head.as_ref().expect("a head").hash.clone();
        for s in self.seats.iter_mut().filter(|s| s.up) {
            for from in reporters.iter().filter(|n| **n != s.name) {
                self.next += 1;
                let sample = HeightHash { height: top, hash: hash.clone() };
                wire(&mut s.st, from, 1_000 + self.next, WorkspaceEvent::chain_request(top + 1, vec![sample]));
            }
        }
    }

    /// Everybody up and serving.
    pub(super) fn serving(names: &[&str]) -> Self {
        let mut w = Self::new(names);
        w.heads(names);
        w
    }

    fn call_as(&mut self, key: &ConsulateKey, name: &str, ask: ExternalAsk) -> Door {
        let rt = self._rt.handle().clone();
        let _guard = rt.enter();
        let call = ExternalCall { key: KeyText(key.to_text().to_string()), ask, scope: None };
        match self.st(name).cmd_consulate_external(&call).expect("a reply") {
            Reply::ConsulateExternal { result } => *result,
            other => panic!("{other:?}"),
        }
    }

    pub(super) fn call(&mut self, name: &str, ask: ExternalAsk) -> Door {
        let key = ConsulateKey::parse(&self.key.to_text()).expect("a key");
        self.call_as(&key, name, ask)
    }

    /// `(status, created)` of what `ask` gave.
    fn request_call(&mut self, name: &str, ask: ExternalAsk) -> (RequestStatus, bool) {
        match self.call(name, ask).expect("an answer") {
            ExternalAnswer::Request { status, created } => (status, created),
            other => panic!("{other:?}"),
        }
    }

    pub(super) fn take_in(&mut self, name: &str, idem: &str) -> String {
        let (s, created) = self.request_call(name, submission(idem, "text"));
        assert!(created);
        s.id
    }

    fn status(&mut self, name: &str, id: &str) -> Status {
        self.request_call(name, ExternalAsk::Status { id: x(id) }).0.status
    }

    fn result(&mut self, name: &str, id: &str) -> RequestResult {
        match self.call(name, ExternalAsk::Result { id: x(id) }).expect("an answer") {
            ExternalAnswer::Result(r) => *r,
            other => panic!("{other:?}"),
        }
    }

    fn queue(&mut self, name: &str) -> Vec<QueueEntry> {
        match self.call(name, ExternalAsk::Queue).expect("an answer") {
            ExternalAnswer::Queue { entries, .. } => entries,
            other => panic!("{other:?}"),
        }
    }

    /// An answer `by` writes, held by everybody; its version.
    fn draft(&mut self, id: &str, by: &str, n: usize, text: &str) -> String {
        let c = self.content(id, by, n, text);
        let version = c.version.clone();
        self.st(by).ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
        self.run(4);
        version
    }

    /// Time passes with one beat a minute.
    fn pass(&mut self, secs: u64) {
        let mut left = secs;
        while left > 0 {
            let step = left.min(60);
            self.now += step - 1;
            self.run(1);
            left -= step;
        }
    }

    /// Until `name` holds `ids` again and is caught up.
    fn until_held(&mut self, name: &str, ids: &[&String]) {
        for _ in 0..200 {
            self.run(1);
            if self.st(name).ext_synced() && ids.iter().all(|id| self.life(name, id).is_some()) {
                return;
            }
        }
        panic!("{name} never caught up");
    }

    fn list(&mut self, name: &str, query: &ListQuery) -> ListView {
        match self.st(name).ask(crate::Caller::Window, Command::ConsulateList { query: query.clone() }).expect("a list") {
            Reply::ConsulateList(v) => *v,
            other => panic!("{other:?}"),
        }
    }

    fn read(&mut self, name: &str, id: &str) -> ItemView {
        match self.st(name).ask(crate::Caller::Window, Command::ConsulateRead { id: id.to_string() }).expect("an item") {
            Reply::ConsulateItem(v) => *v,
            other => panic!("{other:?}"),
        }
    }

    fn state(&mut self, name: &str, id: &str) -> ItemState {
        self.read(name, id).row.state
    }
}

// --- the door ----------------------------------------------------------------

#[test]
fn an_identical_retry_uses_no_slot() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let (again, created) = w.request_call("a", submission("one", "text"));
    assert_eq!((again.id.as_str(), created, again.intake), (id.as_str(), false, Some(IntakeState::Stored)));
    w.run(8);
    let (there, created) = w.request_call("b", submission("one", "text"));
    assert_eq!((there.id.as_str(), created, there.intake), (id.as_str(), false, Some(IntakeState::Replicated)));
    assert_eq!(code(w.call("b", submission("one", "other"))), Code::Conflict);
    for n in 0..4 {
        w.take_in("a", &format!("more{n}"));
    }
    assert_eq!(code(w.call("a", submission("six", "text"))), Code::LimitOpen);
    assert!(!w.request_call("a", submission("one", "text")).1, "a repeat passes over the limit");
    assert_eq!(w.open("a").shelf.roots().count(), 5);
}

/// The key was renewed meanwhile: its salt is another, the request is not.
#[test]
fn a_retry_after_a_renewal_finds_its_request() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let new = ConsulateKey::draw_for(w.key.id()).expect("random");
    let mut set = key_set(&new);
    set["rev"] = json!(2);
    set["gen"] = json!(2);
    set["past"] = json!([w.key.pk()]);
    w.commit(set);
    w.heads(&ABC);
    assert_eq!(code(w.call("a", ExternalAsk::Check)), Code::InvalidKey, "no overlap");
    match w.call_as(&new, "a", submission("one", "text")).expect("found") {
        ExternalAnswer::Request { status, created } => assert_eq!((status.id, created), (id, false)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn two_partitions_show_6_of_5() {
    let mut w = World::serving(&ABC);
    let cut = |w: &mut World| w.beat_with(|from, to, _| from != "b" && to != "b");
    for n in 0..3 {
        w.take_in("a", &format!("a{n}"));
        w.take_in("b", &format!("b{n}"));
        cut(&mut w);
    }
    for name in ABC {
        w.restart(name);
    }
    w.run(30);
    for name in ["a", "b"] {
        assert_eq!(code(w.call(name, submission("more", "t"))), Code::LimitOpen);
        let Reply::ConsulateKeys(k) = w.st(name).cmd_consulate_keys().expect("keys") else { panic!("keys") };
        assert_eq!((k.keys[0].open, k.keys[0].effective.open), (6, 5), "{name}");
    }
}

#[test]
fn submissions_have_a_window_over_all_instances() {
    let mut w = World::serving(&ABC);
    w.commit(json!({ "op": "settings", "rev": 1, "retention_secs": 259_200,
        "limits": { "open": 50, "bytes": 1_024, "per_min": 2, "per_hour": 3, "polls_per_min": 60 } }));
    w.heads(&ABC);
    w.take_in("a", "one");
    w.take_in("b", "two");
    w.run(6);
    let over = w.call("c", submission("three", "t")).expect_err("refused");
    assert_eq!((over.code, over.retry_after_seconds), (Code::RateLimited, Some(54)));
    w.restart("c");
    w.run(1);
    assert_eq!(code(w.call("c", submission("three", "t"))), Code::RateLimited, "a restart forgets nothing");
    w.run(60);
    w.take_in("c", "three");
    w.run(61);
    let over = w.call("a", submission("four", "t")).expect_err("refused");
    assert!(over.code == Code::RateLimited && over.retry_after_seconds.is_some_and(|s| s > 3_000), "{over:?}");
    let big = submission("big", &"q".repeat(1_025));
    assert_eq!(code(w.call("a", big)), Code::TooLarge);
}

#[test]
fn polls_have_a_window_that_submits_confirms_and_cancels_do_not_use() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    for _ in 0..60 {
        w.status("a", &id);
    }
    let over = w.call("a", ExternalAsk::Queue).expect_err("refused");
    assert_eq!((over.code, over.retry_after_seconds), (Code::RateLimited, Some(60)));
    w.take_in("a", "two");
    for _ in 0..58 {
        assert!(!w.request_call("a", submission("one", "text")).1);
    }
    assert_eq!(code(w.call("a", submission("one", "text"))), Code::RateLimited);
    assert_eq!(code(w.call("a", ExternalAsk::Confirm { id: x(&id) })), Code::NotFound, "not over its window");
    assert_eq!(w.request_call("a", ExternalAsk::Cancel { id: x(&id) }).0.status, Status::CancelRequested);
    w.run(61);
    assert_eq!(w.status("a", &id), Status::Withdrawn, "the window is open again");
}

#[test]
fn unknown_and_foreign_read_alike() {
    let mut w = World::serving(&ABC);
    let other = ConsulateKey::draw().expect("random");
    w.commit(key_set(&other));
    w.heads(&ABC);
    let (request, note) = (w.take_in("a", "one"), w.write("a", 1));
    w.run(6);
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(2);
    assert_eq!(w.queue("a").len(), 1);
    let gone = "77".repeat(32);
    let asks = |id: &str| {
        let id = || x(id);
        [
            ExternalAsk::Status { id: id() },
            ExternalAsk::Result { id: id() },
            ExternalAsk::Cancel { id: id() },
            ExternalAsk::Message { id: id() },
            ExternalAsk::Confirm { id: id() },
            ExternalAsk::Submit { idempotency_key: x("n"), text: Some(x("t")), json: None, about: Some(id()), files: Vec::new() },
        ]
    };
    let unknown: Vec<Door> = asks(&gone).into_iter().map(|a| w.call_as(&other, "a", a)).collect();
    assert!(unknown.iter().all(|d| d.as_ref().is_err_and(|e| e.code == Code::NotFound)), "{unknown:?}");
    for id in [request.as_str(), &note, "no id", &note.to_uppercase()] {
        let foreign: Vec<Door> = asks(id).into_iter().map(|a| w.call_as(&other, "a", a)).collect();
        assert_eq!(foreign, unknown, "{id}");
    }
    assert!(w.call_as(&other, "a", ExternalAsk::Queue).is_ok_and(|q| q.body()["entries"] == json!([])));
    // the own kinds do not mix either
    assert_eq!(code(w.call("a", ExternalAsk::Status { id: x(&note) })), Code::NotFound);
    assert_eq!(code(w.call("a", ExternalAsk::Message { id: x(&request) })), Code::NotFound);
}

/// Right after a block only the others' reports on it are missing.
#[test]
fn after_a_block_the_client_comes_back_soon() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let retry = |w: &mut World| {
        let e = w.call("a", ExternalAsk::Queue).expect_err("refused");
        assert_eq!(e.code, Code::NotSynced);
        e.retry_after_seconds
    };
    w.commit(discard(&w, &id));
    assert_eq!(retry(&mut w), Some(5));
    let rival = w.b.blocks[1].clone();
    w.st("a").chain.fork_candidates.insert(9, rival);
    assert_eq!(retry(&mut w), Some(60), "a fork is open");
    w.st("a").chain.fork_candidates.clear();
    w.commit(mode(1, "paused", 0));
    assert_eq!(retry(&mut w), Some(60), "two blocks nobody showed");
    w.heads(&ABC);
    assert!(w.call("a", ExternalAsk::Queue).is_ok());
    w.commit(mode(2, "on", 0));
    w.pass(780);
    assert_eq!(retry(&mut w), Some(60), "nobody heard for 12 minutes");
}

/// What a peer lists and this seat lacks may be the one asked for.
#[test]
fn an_id_that_may_be_on_its_way_is_not_unknown() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let own_rows = |f: &[u8]| matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Summary { .. }));
    w.beat_with(|_, to, _| to != "b");
    w.restart("a");
    for _ in 0..70 {
        w.beat_with(|_, to, f| to != "b" || own_rows(f));
        if w.open("b").sync.lacks(&hash_of(&id)) {
            break;
        }
    }
    assert_eq!(code(w.call("b", ExternalAsk::Status { id: x(&id) })), Code::NotSynced);
    let gone = "77".repeat(32);
    assert_eq!(code(w.call("b", ExternalAsk::Status { id: x(&gone) })), Code::NotFound, "nor does it tell of another");
    w.run(130);
    assert_eq!(w.status("b", &id), Status::Open);
    assert_eq!(code(w.call("b", ExternalAsk::Status { id: x("no id") })), Code::NotFound);
}

#[test]
fn an_isolated_instance_serves_nobody() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let other = ConsulateKey::draw().expect("random");
    let refused = |w: &mut World, name: &str, why: &str| {
        assert_eq!(code(w.call(name, ExternalAsk::Status { id: x(&id) })), Code::NotSynced, "{why}");
        assert_eq!(code(w.call_as(&other, name, ExternalAsk::Check)), Code::InvalidKey, "nothing is said to a stranger");
    };
    w.now += 700;
    w.run(1);
    assert!(w.call("a", ExternalAsk::Check).is_ok());
    w.pass(60);
    refused(&mut w, "a", "no head for 12 minutes");
    w.heads(&["b"]);
    assert!(w.call("a", ExternalAsk::Check).is_ok(), "one other seat is n-m");
    refused(&mut w, "b", "nobody told it");
    w.heads(&ABC);
    w.commit(discard(&w, &id));
    refused(&mut w, "a", "nobody showed this head");
    w.heads(&ABC);
    assert!(w.call("a", ExternalAsk::Check).is_ok());
    let rival = w.b.blocks[1].clone();
    w.st("a").chain.fork_candidates.insert(9, rival);
    refused(&mut w, "a", "a fork is open");
    w.st("a").chain.fork_candidates.clear();
    w.lose_store("a");
    refused(&mut w, "a", "no store");
}

#[test]
fn the_mode_holds_at_every_door() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.commit(mode(1, "paused", 0));
    w.heads(&ABC);
    let paused = w.call("a", submission("two", "t")).expect_err("refused");
    assert_eq!((paused.code, paused.retry_after_seconds), (Code::Paused, Some(3_600)));
    assert_eq!(w.status("a", &id), Status::Open);
    assert_eq!(w.request_call("a", ExternalAsk::Cancel { id: x(&id) }).0.status, Status::CancelRequested);
    w.commit(mode(2, "off", 2));
    w.heads(&ABC);
    let id = || x(&id);
    for ask in [
        submission("two", "t"),
        ExternalAsk::Status { id: id() },
        ExternalAsk::Result { id: id() },
        ExternalAsk::Cancel { id: id() },
        ExternalAsk::Queue,
        ExternalAsk::Message { id: id() },
        ExternalAsk::Confirm { id: id() },
    ] {
        assert_eq!(code(w.call("a", ask.clone())), Code::Paused, "{ask:?}");
    }
    w.commit(mode(3, "on", 2));
    w.heads(&ABC);
    assert_eq!(w.status("a", &id().0), Status::Discarded, "off ended it");
}

#[test]
fn a_malformed_request_is_refused() {
    let mut w = World::serving(&ABC);
    let ask = |idem: &str, text: Option<&str>, json: Option<&str>| ExternalAsk::Submit {
        idempotency_key: x(idem),
        text: text.map(x),
        json: json.map(x),
        about: None,
        files: Vec::new(),
    };
    for bad in [
        ask("", Some("t"), None),
        ask("ü", Some("t"), None),
        ask("one", None, None),
        ask("one", Some(""), None),
        ask("one", None, Some("{")),
        ask("one", None, Some("{\"a\":1,\"a\":2}")),
        ask("one", None, Some("[123456789012345678901234567890]")),
    ] {
        assert_eq!(code(w.call("a", bad.clone())), Code::BadRequest, "{bad:?}");
    }
    let good = ask("one", None, Some("{ \"b\": 1, \"a\": 18446744073709551615 }"));
    let (s, created) = w.request_call("a", good);
    assert!(created);
    let seen = w.read("a", &s.id).row.external.expect("from outside");
    assert_eq!(seen.json.as_deref(), Some("{\"a\":18446744073709551615,\"b\":1}"));
    assert!(seen.untrusted && seen.via_seat == "a" && w.key.id().starts_with(&seen.via_key));
}

// --- withdrawal ----------------------------------------------------------------

#[test]
fn quorum_withdraws_and_no_block_follows() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    let vote = answer(&w, &id, &version);
    w.card("b", 70, &vote);
    assert_eq!(w.state("b", &id), ItemState::Vote);
    assert_eq!(w.request_call("a", ExternalAsk::Cancel { id: x(&id) }).0.status, Status::CancelRequested);
    assert!(w.st("a").cmd_consulate_discard(id.clone()).is_err(), "no new card");
    w.run(8);
    for name in ABC {
        assert_eq!(w.closed(name, &id).map(|c| c.kind), Some(ClosedKind::Withdrawn), "{name}");
        assert_eq!(w.status(name, &id), Status::Withdrawn);
        assert!(w.st(name).ext_sign_blocker(&vote).is_some());
    }
    assert_eq!(w.request_call("b", ExternalAsk::Cancel { id: x(&id) }).0.status, Status::Withdrawn, "again");
    let card = w.st("b").proposals[&70].clone();
    assert_eq!((card.state, card.superseded), (ProposalState::Rejected, true));
    assert_eq!(w.state("b", &id), ItemState::Withdrawn);
}

/// This seat's signature is not sent again once the client withdraws.
#[test]
fn a_withdrawal_stops_the_resend() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let vote = discard(&w, &id);
    w.card("b", 70, &vote);
    w.st("b").chain_sign_and_gossip_approval(70);
    let resends = |w: &mut World| {
        let st = w.st("b");
        st.chain.resent_at.clear();
        st.resend_standing_approvals();
        st.approves(70) && st.chain.resent_at.contains_key(&70)
    };
    assert!(resends(&mut w));
    w.request_call("a", ExternalAsk::Cancel { id: x(&id) });
    // held here, not closed yet
    w.beat_with(|_, to, _| to == "b");
    assert_eq!(w.closed("b", &id), None);
    assert!(!resends(&mut w));
}

#[test]
fn a_sealed_answer_beats_a_withdrawal() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.heads(&["b"]);
    assert_eq!(w.request_call("a", ExternalAsk::Cancel { id: x(&id) }).0.status, Status::CancelRequested);
    w.run(8);
    assert_eq!(w.status("a", &id), Status::CancelRequested, "decided, not released");
    w.heads(&ABC);
    w.run(1);
    let r = w.result("a", &id);
    assert_eq!((r.status.status, r.answer_id), (Status::Answered, Some(version)));
    assert_eq!(w.request_call("a", ExternalAsk::Cancel { id: x(&id) }).0.status, Status::Answered);
}

// --- release -------------------------------------------------------------------

#[test]
fn a_final_answer_leaves_at_once() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "the answer");
    w.commit(answer(&w, &id, &version));
    w.heads(&ABC);
    w.run(1);
    for name in ABC {
        let r = w.result(name, &id);
        assert_eq!((r.status.status, r.answer_id.as_ref()), (Status::Answered, Some(&version)), "{name}");
        assert_eq!(r.text, Some(x("the answer")));
        let closed = w.closed(name, &id).expect("closed").at;
        assert_eq!(r.available_until, Some(closed + RETENTION));
        assert!(r.replaces.is_empty() && !r.status.revised);
        assert_eq!(w.life(name, &id).expect("held").released, std::slice::from_ref(&version));
    }
    w.run(4);
    assert_eq!(w.mark("a", &id, "c").expect("a mark").released, [version]);
    assert_eq!(w.state("a", &id), ItemState::Answered);
}

#[test]
fn release_waits_ten_minutes_without_a_fork() {
    let mut w = World::serving(&ABC);
    let (id, no) = (w.take_in("a", "one"), w.take_in("a", "two"));
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.commit(discard(&w, &no));
    w.heads(&["b"]);
    w.run(1);
    assert_eq!(w.state("a", &id), ItemState::Decided);
    assert!(w.st("a").effects_waiting().iter().any(|e| e.effect == GatedEffect::ConsulateRelease && e.id == id));
    w.pass(300);
    w.restart("a");
    w.pass(240);
    w.heads(&["b"]);
    for i in [&id, &no] {
        assert_eq!(w.status("a", i), Status::Open);
    }
    assert!(w.result("a", &id).answer_id.is_none() && w.queue("a").is_empty());
    let view = w.read("a", &id);
    assert!(view.release.is_some_and(|r| r.secs > 0 && r.secs <= 120 && r.held.is_none()));
    // the restart may have cost one saving interval
    w.pass(120);
    w.heads(&["b"]);
    assert_eq!((w.status("a", &id), w.status("a", &no)), (Status::Answered, Status::Discarded));
    assert!(w.read("a", &id).release.is_none() && w.st("a").effects_waiting().is_empty());
}

/// A beat after a standstill does not count the standstill.
#[test]
fn a_standstill_is_no_waiting() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(discard(&w, &id));
    w.run(2);
    w.now += 10 * RELEASE_WAIT_SECS;
    w.run(2);
    assert!(!w.life("a", &id).expect("held").let_out);
}

#[test]
fn a_fork_stops_the_clock() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(discard(&w, &id));
    w.pass(300);
    let rival = w.b.blocks[1].clone();
    w.st("a").chain.fork_candidates.insert(9, rival);
    w.pass(1_200);
    assert!(!w.life("a", &id).expect("held").let_out);
    assert_eq!(w.read("a", &id).release.and_then(|r| r.held).as_deref(), Some("a fork is open"));
    assert!(w.st("a").cmd_release_effects().is_err());
    // nor does what looks final leave
    w.heads(&ABC);
    w.pass(60);
    assert!(!w.life("a", &id).expect("held").let_out);
    w.st("a").chain.fork_candidates.clear();
    w.run(1);
    assert!(w.life("a", &id).expect("held").let_out, "final and no fork");
}

#[test]
fn the_time_before_a_fork_counts_after_it() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(discard(&w, &id));
    w.pass(300);
    let rival = w.b.blocks[1].clone();
    w.st("a").chain.fork_candidates.insert(9, rival);
    w.pass(600);
    w.st("a").chain.fork_candidates.clear();
    w.pass(240);
    assert!(!w.life("a", &id).expect("held").let_out);
    w.pass(120);
    assert!(w.life("a", &id).expect("held").let_out);
}

#[test]
fn pause_holds_the_release() {
    let mut w = World::serving(&ABC);
    let (id, note) = (w.take_in("a", "one"), w.write("b", 1));
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.commit(send(&w, &note));
    w.commit(mode(1, "paused", 0));
    w.heads(&ABC);
    w.pass(1_200);
    w.restart("a");
    w.pass(120);
    w.heads(&ABC);
    assert_eq!(w.status("a", &id), Status::Open);
    assert!(w.queue("a").is_empty());
    assert_eq!(code(w.call("a", ExternalAsk::Message { id: x(&note) })), Code::NotFound);
    assert_eq!(w.read("a", &id).release.and_then(|r| r.held).as_deref(), Some("paused"));
    assert!(w.st("a").effects_waiting().is_empty(), "the operator cannot end the DAO's pause");
    assert!(matches!(w.st("a").cmd_release_effects(), Ok(Reply::Released { count: 0 })));
    w.now += 2 * RETENTION;
    w.run(1);
    w.commit(mode(2, "on", 0));
    w.heads(&ABC);
    w.run(1);
    let kinds: Vec<_> = w.queue("a").iter().map(|e| (e.kind, e.id.clone())).collect();
    assert_eq!(kinds, [(QueueKind::Answer, id.clone()), (QueueKind::Message, note)], "in the order of the blocks");
    // the pause took nothing from the client's time
    assert_eq!(w.result("a", &id).available_until, Some(w.now + RETENTION));
}

#[test]
fn a_displaced_answer_reopens() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let (first, second) = (w.draft(&id, "b", 1, "first"), w.draft(&id, "b", 2, "second"));
    let without = w.b.clone();
    w.commit(answer(&w, &id, &first));
    w.heads(&ABC);
    w.run(6);
    assert_eq!(w.queue("a").len(), 1);
    assert_eq!(code(w.call("a", ExternalAsk::Confirm { id: x(&id) })), Code::NotFound);
    let confirmed = w.call("a", ExternalAsk::Confirm { id: x(&first) }).expect("confirmed");
    assert_eq!(confirmed.body(), json!({ "id": first }));
    assert!(w.queue("a").is_empty() && w.state("a", &id) == ItemState::Fetched);
    for name in ABC {
        w.st(name).adopt_chain(without.blocks.clone());
    }
    w.b = without;
    w.run(5);
    w.heads(&ABC);
    let r = w.result("a", &id);
    assert_eq!((r.status.status, r.status.revised, r.answer_id), (Status::Open, true, None));
    assert_eq!(code(w.call("a", ExternalAsk::Confirm { id: x(&id) })), Code::NotFound);
    w.commit(answer(&w, &id, &second));
    w.heads(&ABC);
    w.run(1);
    let r = w.result("a", &id);
    assert_eq!(code(w.call("b", ExternalAsk::Confirm { id: x(&first) })), Code::NotFound, "late receipt");
    assert_eq!((r.answer_id.as_ref(), r.replaces, r.text), (Some(&second), vec![first], Some(x("second"))));
    assert_eq!(w.queue("b").first().and_then(|e| e.answer_id.as_ref()), Some(&second), "back in the queue");
    w.call("b", ExternalAsk::Confirm { id: x(&second) }).expect("current version");
    w.run(5);
    assert!(w.queue("a").is_empty());
}

/// The same decision in another block waits its own ten minutes.
#[test]
fn another_block_starts_the_wait_again() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let without = w.b.clone();
    w.commit(discard(&w, &id));
    w.pass(540);
    for name in ABC {
        w.st(name).adopt_chain(without.blocks.clone());
    }
    w.b = without;
    w.commit(mode(1, "on", 0));
    w.commit(discard(&w, &id));
    w.pass(120);
    assert!(w.closed("a", &id).is_some() && !w.life("a", &id).expect("held").let_out);
    w.pass(540);
    assert!(w.life("a", &id).expect("held").let_out);
}

#[test]
fn a_seat_cannot_shorten_the_consulates_release_wait() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let note = w.write("b", 1);
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.commit(send(&w, &note));
    w.heads(&["a", "b"]);
    w.run(1);
    assert!(!GatedEffect::ConsulateRelease.releasable());
    assert!(matches!(w.st("a").cmd_release_effects(), Ok(Reply::Released { count: 0 })));
    assert!(w.queue("a").is_empty());
    assert_eq!(w.status("a", &id), Status::Open);
    w.heads(&ABC);
    w.run(1);
    assert_eq!(w.queue("a").len(), 2);
    assert_eq!(w.status("a", &id), Status::Answered);
}

/// A release that does not reach the disk did not happen.
#[test]
fn a_release_is_written_before_it_is_read() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(discard(&w, &id));
    w.run(1);
    let active = w.st("a").active.take();
    w.heads(&ABC);
    w.run(3);
    assert!(!w.life("a", &id).expect("held").let_out);
    w.st("a").active = active;
    w.run(3);
    assert_eq!(w.status("a", &id), Status::Discarded);
}

/// An answer nobody here has the text of does not leave.
#[test]
fn an_answer_without_its_text_waits() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let c = w.content(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &c.version));
    w.heads(&ABC);
    w.run(3);
    assert_eq!(w.status("a", &id), Status::Open);
    w.st("b").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    w.run(5);
    assert_eq!(w.status("a", &id), Status::Answered);
}

// --- off, revoked, gone ----------------------------------------------------------

#[test]
fn off_drops_what_was_not_released() {
    let mut w = World::serving(&ABC);
    let (open, decided, out) = (w.take_in("a", "one"), w.take_in("a", "two"), w.take_in("a", "three"));
    let (note, sent) = (w.write("a", 1), w.write("a", 2));
    w.run(6);
    w.commit(discard(&w, &out));
    w.commit(send(&w, &sent));
    w.heads(&ABC);
    w.run(1);
    let version = w.draft(&decided, "b", 1, "answer");
    w.commit(answer(&w, &decided, &version));
    w.commit(send(&w, &note));
    w.commit(mode(1, "off", 1));
    w.heads(&ABC);
    w.pass(1_200);
    assert!(!w.life("a", &decided).expect("held").let_out, "nothing leaves while off");
    assert_eq!(w.closed("a", &open).map(|c| c.kind), Some(ClosedKind::Off));
    assert_eq!(w.closed("a", &note).map(|c| c.kind), Some(ClosedKind::Off));
    w.commit(mode(2, "on", 1));
    w.heads(&ABC);
    w.run(1);
    assert_eq!(w.status("a", &open), Status::Discarded);
    assert_eq!(w.queue("a").iter().filter(|e| e.kind == QueueKind::Message).map(|e| e.id.clone()).collect::<Vec<_>>(), [sent]);
    assert_eq!(code(w.call("a", ExternalAsk::Message { id: x(&note) })), Code::NotFound);
}

/// Decided, never let out, deleted while off: the client is not told of an
/// answer it can no longer read.
#[test]
fn an_answer_that_never_left_reads_discarded() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.commit(mode(1, "off", 1));
    w.run(2);
    w.skip(RETENTION + 100);
    w.commit(mode(2, "on", 1));
    w.heads(&ABC);
    let (s, _) = w.request_call("a", ExternalAsk::Status { id: x(&id) });
    assert_eq!((s.status, s.expired), (Status::Discarded, true));
}

/// A seat that comes later keeps it no longer than the others.
#[test]
fn a_late_release_does_not_start_the_retention_again() {
    let mut w = World::serving(&ABC);
    let (one, two) = (w.take_in("a", "one"), w.take_in("a", "two"));
    w.run(6);
    let version = w.draft(&one, "b", 1, "answer");
    w.commit(answer(&w, &one, &version));
    w.commit(discard(&w, &two));
    w.heads(&ABC);
    w.run(4);
    let ends = [w.closed("a", &one).expect("closed").at, w.closed("a", &two).expect("closed").at];
    w.pass(100_000);
    w.lose_store("c");
    w.heads(&ABC);
    w.run(200);
    w.heads(&ABC);
    w.run(5);
    let r = w.result("c", &one);
    assert_eq!((r.text, r.available_until), (Some(x("answer")), Some(ends[0] + RETENTION)));
    assert_eq!(w.closed("c", &two).expect("closed").at, ends[1]);
    w.skip(ends[0] + RETENTION - w.now);
    for name in ABC {
        assert!(w.life(name, &one).is_none(), "{name}");
    }
}

/// A seat that lost its store waits a minute for the others' marks: until
/// its own release it sends a client on for what they have answered.
#[test]
fn a_seat_that_rejoined_sends_the_client_on() {
    let mut w = World::serving(&ABC);
    let (one, two, open) = (w.take_in("a", "one"), w.take_in("a", "two"), w.take_in("a", "three"));
    w.run(6);
    let version = w.draft(&one, "b", 1, "answer");
    w.commit(answer(&w, &one, &version));
    w.commit(discard(&w, &two));
    w.heads(&ABC);
    w.run(4);
    w.pass(1_200);
    w.lose_store("c");
    w.heads(&ABC);
    w.until_held("c", &[&one, &two, &open]);
    w.heads(&ABC);
    for id in [&one, &two] {
        assert!(w.closed("c", id).is_none(), "still waits for the marks");
        assert_eq!(code(w.call("c", ExternalAsk::Status { id: x(id) })), Code::NotSynced);
        assert_eq!(code(w.call("c", ExternalAsk::Result { id: x(id) })), Code::NotSynced);
        assert_eq!(code(w.call("c", ExternalAsk::Cancel { id: x(id) })), Code::NotSynced);
        let view = w.read("c", id);
        assert!(view.row.state == ItemState::Decided && view.client_sees.is_none());
    }
    assert_eq!((w.read("c", &one).row.tile, w.read("c", &two).row.tile), (Tile::Done, Tile::Discarded));
    assert_eq!(w.status("c", &open), Status::Open);
    let key = w.key.id().to_string();
    assert_eq!(w.st("c").open_per_key().get(&key), Some(&1), "the others count one");
    w.take_in("c", "four");
    w.run(60);
    w.heads(&ABC);
    w.run(3);
    assert_eq!((w.status("c", &one), w.status("c", &two)), (Status::Answered, Status::Discarded));
}

/// A seat still waiting for finality says `open`, also just after the others
/// released, and whatever one seat says; long after enough of them it sends
/// the client on.
#[test]
fn a_seat_behind_the_others_release_sends_the_client_on() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.heads(&["b"]);
    w.run(1);
    for name in ["a", "c"] {
        assert_eq!(w.status(name, &id), Status::Open, "{name}");
    }
    for from in ["c", "b"] {
        w.pass(120);
        assert_eq!(w.status("a", &id), Status::Open, "one seat's word is not enough");
        w.seats.iter_mut().for_each(|s| s.up = s.name == from);
        w.heads(&ABC);
        w.run(1);
        w.seats.iter_mut().for_each(|s| s.up = true);
        w.run(6);
        assert_eq!(w.mark("a", &id, from).expect("a mark").released, std::slice::from_ref(&version));
    }
    assert_eq!((w.status("a", &id), w.status("b", &id)), (Status::Open, Status::Answered));
    w.pass(120);
    assert_eq!(code(w.call("a", ExternalAsk::Status { id: x(&id) })), Code::NotSynced);
    let view = w.read("a", &id);
    assert!(view.row.state == ItemState::Decided && view.client_sees.is_none());
    w.heads(&ABC);
    w.run(1);
    assert_eq!(w.status("a", &id), Status::Answered);
}

/// Nobody released it, so a seat that rejoined says what the others say.
#[test]
fn a_seat_that_rejoined_in_a_pause_says_open() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(mode(1, "paused", 0));
    w.commit(discard(&w, &id));
    w.heads(&ABC);
    w.pass(1_200);
    w.lose_store("c");
    w.heads(&ABC);
    w.until_held("c", &[&id]);
    for _ in 0..5 {
        w.run(20);
        w.heads(&ABC);
        assert_eq!((w.status("a", &id), w.status("c", &id)), (Status::Open, Status::Open));
    }
}

/// An answer whose text nobody holds: not for ever `not_synced`, and every
/// seat ends alike.
#[test]
fn an_answer_whose_text_is_gone_ends() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let c = w.content(&id, "b", 1, "answer");
    w.commit(mode(1, "paused", 0));
    w.commit(answer(&w, &id, &c.version));
    w.heads(&ABC);
    w.run(3);
    w.skip(2 * RETENTION);
    w.heads(&ABC);
    assert_eq!(w.status("a", &id), Status::Open, "a pause holds it back");
    w.commit(mode(2, "on", 0));
    w.heads(&ABC);
    w.run(3);
    assert_eq!(w.status("a", &id), Status::Open, "the text may be on its way");
    w.pass(120);
    w.heads(&ABC);
    assert_eq!(code(w.call("a", ExternalAsk::Status { id: x(&id) })), Code::NotSynced);
    w.pass(3_600);
    w.heads(&ABC);
    for name in ABC {
        let (s, _) = w.request_call(name, ExternalAsk::Status { id: x(&id) });
        assert_eq!((s.status, s.expired), (Status::Answered, true), "{name}");
    }
}

/// The retention runs on while off: what is over its time does not come
/// back with `on`, nor from a seat that slept through it.
#[test]
fn the_retention_runs_on_while_off() {
    let mut w = World::serving(&ABC);
    let (early, late, open) = (w.take_in("a", "one"), w.take_in("a", "two"), w.take_in("a", "three"));
    let note = w.write("a", 1);
    w.run(6);
    let first = w.draft(&early, "b", 1, "first");
    let second = w.draft(&late, "b", 2, "second");
    w.commit(answer(&w, &early, &first));
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(4);
    w.pass(40_000);
    w.commit(answer(&w, &late, &second));
    w.heads(&ABC);
    w.run(4);
    let until = w.result("a", &late).available_until.expect("released");
    w.commit(mode(1, "off", 1));
    w.heads(&ABC);
    w.run(4);
    let c = w.at("c");
    w.seats[c].up = false;
    w.skip(RETENTION - 20_000);
    for name in ["a", "b"] {
        assert!(w.life(name, &early).is_none() && w.life(name, &note).is_none(), "{name} drops it while off");
        assert!(w.life(name, &late).is_some());
    }
    assert!(w.life("c", &early).is_some(), "it slept");
    w.commit(mode(2, "on", 1));
    let on = w.b.blocks.last().expect("a head").clone();
    w.seats[c].up = true;
    w.st("c").receive_block(on);
    w.run(1);
    w.heads(&ABC);
    w.run(130);
    for name in ABC {
        assert!(w.life(name, &early).is_none() && w.life(name, &note).is_none(), "{name}");
        let r = w.result(name, &early);
        assert_eq!((r.status.status, r.status.expired, r.text), (Status::Answered, true, None), "{name}");
        assert_eq!(code(w.call(name, ExternalAsk::Message { id: x(&note) })), Code::NotFound);
        let r = w.result(name, &late);
        assert_eq!((r.text, r.available_until), (Some(x("second")), Some(until)), "{name}: its time did not start again");
        assert_eq!(w.status(name, &open), Status::Discarded);
    }
    w.skip(until - w.now);
    w.heads(&ABC);
    w.run(2);
    for name in ABC {
        assert!(w.life(name, &late).is_none(), "{name}");
        assert_eq!(w.result(name, &late).text, None);
    }
}

#[test]
fn a_revoked_key_reads_nothing() {
    let mut w = World::serving(&ABC);
    let (id, open, note) = (w.take_in("a", "one"), w.take_in("a", "two"), w.write("a", 1));
    w.run(6);
    w.commit(discard(&w, &id));
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(1);
    assert_eq!(w.status("a", &id), Status::Discarded);
    assert!(w.call("a", ExternalAsk::Message { id: x(&note) }).is_ok());
    // a seat that approved it stops at once
    let revoke = json!({ "op": "key_revoke", "key": w.key.id() });
    w.card("b", 71, &revoke);
    w.st("b").chain_sign_and_gossip_approval(71);
    for ask in [ExternalAsk::Status { id: x(&id) }, ExternalAsk::Capabilities] {
        assert_eq!(code(w.call("b", ask)), Code::InvalidKey);
    }
    let more = w.message("b", 9, None, 0);
    w.st("b").ext_put_local(vec![ExtRecord::Message(more.clone())]).expect("kept");
    let vote = send(&w, &more.id);
    assert_eq!(w.st("b").ext_sign_blocker(&vote), Some(Why::KeyStopped));
    assert!(w.call("a", ExternalAsk::Queue).is_ok());
    w.commit(revoke);
    w.heads(&ABC);
    w.run(2);
    for ask in [ExternalAsk::Status { id: x(&id) }, ExternalAsk::Queue, ExternalAsk::Message { id: x(&note) }, ExternalAsk::Capabilities] {
        assert_eq!(code(w.call("a", ask)), Code::InvalidKey);
    }
    assert_eq!(w.closed("a", &open).map(|c| c.kind), Some(ClosedKind::Revoked));
    assert_eq!(w.state("a", &open), ItemState::Revoked);
}

#[test]
fn retention_drops_the_content_and_keeps_the_end() {
    let mut w = World::serving(&ABC);
    let (id, note) = (w.take_in("a", "one"), w.write("a", 1));
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(4);
    w.skip(RETENTION + 10);
    w.heads(&ABC);
    let r = w.result("a", &id);
    assert_eq!((r.status.status, r.status.expired, r.answer_id, r.text), (Status::Answered, true, None, None));
    let (again, created) = w.request_call("a", submission("one", "text"));
    assert_eq!((again.id.as_str(), again.expired, created), (id.as_str(), true, false), "a late retry finds it");
    assert_eq!(code(w.call("a", ExternalAsk::Message { id: x(&note) })), Code::NotFound, "unread or not");
    assert_eq!(code(w.call("a", ExternalAsk::Status { id: x(&note) })), Code::NotFound);
    assert!(w.queue("a").is_empty());
    // the end of it is the client's alone
    let other = ConsulateKey::draw().expect("random");
    w.commit(key_set(&other));
    w.heads(&ABC);
    for ask in [ExternalAsk::Status { id: x(&id) }, ExternalAsk::Result { id: x(&id) }, ExternalAsk::Cancel { id: x(&id) }] {
        assert_eq!(code(w.call_as(&other, "a", ask)), Code::NotFound);
    }
    assert!(matches!(w.call_as(&other, "a", submission("one", "text")), Ok(ExternalAnswer::Request { created: true, .. })));
}

// --- messages --------------------------------------------------------------------

#[test]
fn the_dao_sends_without_a_request() {
    let mut w = World::serving(&ABC);
    let key = w.key.id().to_string();
    let send_it = w.st("a").cmd_consulate_send(key.clone(), None, Some("news".into()), Some("{ \"n\": 1 }".into()), vec![]);
    assert!(matches!(send_it, Ok(Reply::Proposed { .. })), "{send_it:?}");
    let row = w.list("a", &ListQuery { direction: Some(Direction::Out), ..ListQuery::default() }).rows.remove(0);
    assert_eq!((row.state, row.tile, row.by.as_deref()), (ItemState::Vote, Tile::Discussion, Some("a")));
    assert_eq!((row.preview.as_deref(), row.external.is_none()), (Some("news"), true));
    w.run(6);
    let id = row.id;
    assert_eq!(code(w.call("a", ExternalAsk::Message { id: x(&id) })), Code::NotFound, "not decided");
    w.commit(send(&w, &id));
    w.heads(&ABC);
    w.run(1);
    for name in ABC {
        let until = w.now + RETENTION;
        let q = w.queue(name);
        assert_eq!((q.len(), q[0].kind, q[0].id.as_str(), q[0].available_until), (1, QueueKind::Message, id.as_str(), until));
        let m = w.call(name, ExternalAsk::Message { id: x(&id) }).expect("released").body();
        assert_eq!(m, json!({ "id": id, "text": "news", "json": { "n": 1 }, "available_until": until }));
    }
    assert_eq!(w.state("a", &id), ItemState::Sent);
    w.call("a", ExternalAsk::Confirm { id: x(&id) }).expect("confirmed");
    w.run(5);
    for name in ABC {
        assert!(w.queue(name).is_empty(), "{name}");
        assert_eq!(w.state(name, &id), ItemState::Fetched);
        assert!(w.call(name, ExternalAsk::Confirm { id: x(&id) }).is_ok(), "again alike");
        assert!(w.call(name, ExternalAsk::Message { id: x(&id) }).is_ok(), "still readable");
    }
    assert_eq!(w.confirms("a", &id).len(), 1);
}

#[test]
fn a_message_that_loses_its_vote_makes_room() {
    let mut w = World::serving(&ABC);
    let key = w.key.id().to_string();
    let send_one = |w: &mut World| w.st("a").cmd_consulate_send(key.clone(), None, Some("news".into()), None, vec![]);
    let mut first = 0;
    for n in 0..super::super::consulate::MESSAGES_PER_SEAT {
        let Ok(Reply::Proposed { id, .. }) = send_one(&mut w) else { panic!("message {n}") };
        first = if n == 0 { id.0 } else { first };
    }
    w.run(2);
    assert_eq!(refusal(send_one(&mut w)), "consulate: too many open drafts");
    let of = w.st("a").proposals[&first].payload["id"].as_str().expect("an id").to_string();
    w.st("a").proposals.get_mut(&first).expect("the card").state = ProposalState::Rejected;
    w.run(2);
    assert_eq!(w.closed("a", &of).map(|c| c.kind), Some(ClosedKind::Dropped));
    assert_eq!((w.state("a", &of), w.read("a", &of).row.tile), (ItemState::Dropped, Tile::Ended));
    assert!(send_one(&mut w).is_ok());
    // a block decides after all: chain before cards
    w.commit(send(&w, &of));
    w.heads(&ABC);
    w.run(2);
    assert_eq!(w.closed("a", &of).map(|c| c.kind), Some(ClosedKind::Sent));
}

/// Another seat holds the message before its card: it waits a day for one.
#[test]
fn a_message_without_a_card_waits_for_it() {
    let mut w = World::serving(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    w.pass(3_600);
    assert_eq!(w.closed("b", &id), None);
    w.skip(86_400);
    assert_eq!(w.closed("b", &id).map(|c| c.kind), Some(ClosedKind::Dropped));
    let vote = send(&w, &id);
    w.card("b", 70, &vote);
    w.run(2);
    assert_eq!(w.closed("b", &id), None, "it came late");
}

#[test]
fn a_reply_names_its_message() {
    let mut w = World::serving(&ABC);
    let note = w.write("a", 1);
    w.run(6);
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(1);
    let reply = |about: &str| ExternalAsk::Submit { idempotency_key: x("re"), text: Some(x("t")), json: None, about: Some(x(about)), files: Vec::new() };
    let (s, created) = w.request_call("b", reply(&note));
    assert!(created);
    assert_eq!(code(w.call("b", submission("re", "t"))), Code::Conflict, "the reference is part of it");
    assert!(!w.request_call("b", reply(&note)).1);
    let view = w.read("b", &s.id);
    assert_eq!((view.row.about, view.about_missing), (Some(note), false));
}

// --- the members' side -------------------------------------------------------------

#[test]
fn a_member_answers_and_discards() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    assert_eq!(w.state("a", &id), ItemState::Waiting);
    let none = w.st("a").cmd_consulate_answer(id.clone(), Role::Answer, None, None, vec![]);
    assert!(matches!(none, Err(molt_core::MoltError::Consulate(Why::Malformed(_)))));
    for role in [Role::Approach, Role::Answer] {
        let done = w.st("a").cmd_consulate_answer(id.clone(), role, Some("yes".into()), None, vec![]);
        assert!(matches!(done, Ok(Reply::Proposed { .. })), "{done:?}");
    }
    assert!(w.st("a").cmd_consulate_discard(id.clone()).is_ok());
    let view = w.read("a", &id);
    assert_eq!(view.cards.iter().map(|c| c.op.as_str()).collect::<Vec<_>>(), ["approach", "answer", "discard"]);
    assert_eq!(view.versions.len(), 2);
    assert!(view.versions.iter().all(|v| v.text.as_deref() == Some("yes") && v.by == "a" && !v.decided));
    assert_eq!((view.row.state, view.row.tile, view.row.approvals), (ItemState::Vote, Tile::Discussion, Some(1)));
    let version = view.versions.iter().find(|v| v.role == Role::Answer).expect("an answer").version.clone();
    let approach = view.versions.iter().find(|v| v.role == Role::Approach).expect("an approach").version.clone();
    // an approach cannot be decided as the answer, nor under another key
    let wrong = answer(&w, &id, &approach);
    assert_eq!(w.st("a").ext_sign_blocker(&wrong), Some(Why::VersionUnknown));
    let foreign = json!({ "op": "answer", "request": id, "key": "00000000000000ab", "version": version });
    assert_eq!(w.st("a").ext_sign_blocker(&foreign), Some(Why::RequestUnknown));
    w.run(4);
    let without = w.b.clone();
    w.commit(answer(&w, &id, &version));
    w.heads(&ABC);
    w.run(2);
    let view = w.read("a", &id);
    assert!(view.versions.iter().any(|v| v.decided && v.version == version));
    let states = |v: &ItemView| v.cards.iter().filter(|c| c.id < 100).map(|c| c.state).collect::<Vec<_>>();
    assert_eq!(states(&view), [ProposalState::Rejected; 3]);
    let sees = view.client_sees.expect("released").body();
    assert_eq!((&sees["status"], &sees["answer_id"]), (&json!("answered"), &json!(version)));
    // the block goes: the cards are open again
    w.st("a").adopt_chain(without.blocks.clone());
    w.run(2);
    let view = w.read("a", &id);
    assert_eq!(states(&view), [ProposalState::Proposed; 3]);
    assert!(view.row.revised);
}

/// A card may come before what it names: that is no fault.
#[test]
fn a_card_ahead_of_its_content_says_so() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let c = w.content(&id, "a", 1, "answer");
    let (vote, drop) = (answer(&w, &id, &c.version), discard(&w, &id));
    let note = w.message("a", 1, None, 0);
    let tell = send(&w, &note.id);
    let why = |w: &mut World, p: &Value| w.st("b").ext_sign_blocker(p).map(|r| r.to_string());
    let coming = Some("content still on its way".to_string());
    for p in [&vote, &drop, &tell] {
        assert_eq!(why(&mut w, p), coming, "{p}");
    }
    w.run(6);
    assert_eq!(why(&mut w, &drop), None);
    assert_eq!(why(&mut w, &vote), coming, "the request is here, the answer is not");
    w.st("a").ext_put_local(vec![ExtRecord::Content(c), ExtRecord::Message(note)]).expect("kept");
    w.run(6);
    assert_eq!((why(&mut w, &vote), why(&mut w, &tell)), (None, None));
}

#[test]
fn a_member_command_needs_the_consulate_on() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let key = w.key.id().to_string();
    assert!(w.st("a").cmd_consulate_send("00000000000000ab".into(), None, Some("t".into()), None, vec![]).is_err());
    let gone = Some("77".repeat(32));
    let about = w.st("a").cmd_consulate_send(key.clone(), gone, Some("t".into()), None, vec![]);
    assert_eq!(refusal(about), "consulate: about: not found");
    w.commit(mode(1, "off", 1));
    w.run(1);
    let st = w.st("a");
    let off = molt_core::MoltError::FeatureDisabled("consulate").to_string();
    assert_eq!(refusal(st.cmd_consulate_answer(id.clone(), Role::Answer, Some("t".into()), None, vec![])), off);
    assert_eq!(refusal(st.cmd_consulate_discard(id.clone())), off);
    assert_eq!(refusal(st.cmd_consulate_send(key, None, Some("t".into()), None, vec![])), off);
    assert_eq!(w.state("a", &id), ItemState::Discarded, "reading goes on");
}

#[test]
fn tiles_count_all_pages() {
    let mut w = World::serving(&ABC);
    let ids: Vec<String> = (0..4).map(|n| w.submit("a", &format!("r{n}"), &format!("Text {n}"))).collect();
    let note = w.write("a", 1);
    w.run(6);
    w.commit(discard(&w, &ids[0]));
    w.card("a", 70, &discard(&w, &ids[1]));
    w.run(1);
    let q = ListQuery { page_size: 2, ..ListQuery::default() };
    let v = w.list("a", &q);
    let tiles = Tiles { waiting: 2, discussion: 2, done: 0, discarded: 1, ended: 0 };
    assert_eq!((v.tiles, v.total, v.pages, v.rows.len()), (tiles, 5, 3, 2));
    let last = w.list("a", &ListQuery { page: 9, ..q.clone() });
    assert_eq!((last.page, last.rows.len()), (2, 1));
    let one = w.list("a", &ListQuery { filter: Some(Tile::Waiting), ..q.clone() });
    assert_eq!((one.tiles, one.total), (tiles, 2), "the tiles stay");
    let mine = w.list("a", &ListQuery { my_vote: true, ..q.clone() });
    assert_eq!(mine.rows.iter().map(|r| &r.id).collect::<Vec<_>>(), [&ids[1]]);
    for (search, found) in [("text 2", 1), (&ids[3][..12], 1), (&note[..12], 1), ("nothing", 0)] {
        assert_eq!(w.list("a", &ListQuery { search: search.to_string(), ..q.clone() }).total, found, "{search}");
    }
    let sorted = w.list("a", &ListQuery { ascending: true, sort: molt_core::consulate::view::SortBy::State, page_size: 9, ..q });
    assert!(sorted.rows.windows(2).all(|r| r[0].state <= r[1].state));
}

/// Two answers proposed, one of them without this seat's vote, one text
/// rejected, one request discarded, one message out: counted before paging.
#[test]
fn categories_are_counted_over_all_pages() {
    use molt_core::check::CheckResult;
    use molt_core::consulate::view::{Direction, Pick, Picks};
    let mut w = World::serving(&ABC);
    w.set_up("a");
    let mut ids: Vec<String> = Vec::new();
    for n in 0..5 {
        ids.push(w.submit("a", &format!("r{n}"), &format!("Text {n}")));
        w.run(2);
    }
    let note = w.write("a", 1);
    w.run(6);
    let version = "0".repeat(64);
    w.card("a", 70, &answer(&w, &ids[1], &version));
    w.card("a", 71, &answer(&w, &ids[2], &version));
    w.st("a").proposals.get_mut(&71).expect("a card").decliners.push("a".into());
    let approach = json!({ "op": "approach", "request": ids[3], "key": w.key.id(), "version": version });
    w.card("a", 72, &approach);
    while let Some(i) = w.next("a") {
        let word = if i.id == ids[1] || i.id == ids[0] { CheckResult::Rejected } else { CheckResult::Ok };
        w.submit_word("a", &i, word).expect("taken");
    }
    w.commit(discard(&w, &ids[0]));
    w.run(1);

    let q = ListQuery { page_size: 2, ..ListQuery::default() };
    // the vote and the check of 1 overlap; 3 has a vote and no answer; 4 nothing at all
    let all = Picks { mine: 3, my_vote: 2, check: 1, no_answer: 2, closed: 1 };
    let v = w.list("a", &q);
    assert_eq!((v.picks, v.total, v.rows.len()), (Some(all), 6, 2));
    let held = |w: &mut World, pick: Pick| -> Vec<String> {
        let (mut out, mut page) = (Vec::new(), 0);
        loop {
            let v = w.list("a", &ListQuery { pick: Some(pick), page, ..q.clone() });
            assert_eq!(v.picks, Some(all), "the counts stay");
            out.extend(v.rows.into_iter().map(|r| r.id));
            page += 1;
            if page >= v.pages {
                assert_eq!(usize::try_from(v.total), Ok(out.len()));
                out.sort();
                return out;
            }
        }
    };
    let of = |ns: &[usize]| {
        let mut v: Vec<String> = ns.iter().map(|n| ids[*n].clone()).collect();
        v.sort();
        v
    };
    assert_eq!(held(&mut w, Pick::Mine), of(&[1, 3, 4]));
    assert_eq!(held(&mut w, Pick::MyVote), of(&[1, 3]));
    assert_eq!(held(&mut w, Pick::Check), of(&[1]));
    assert_eq!(held(&mut w, Pick::NoAnswer), of(&[3, 4]));
    assert_eq!(held(&mut w, Pick::Closed), of(&[0]));

    let last = w.list("a", &ListQuery { pick: Some(Pick::Mine), page: 9, ..q.clone() });
    assert_eq!((last.page, last.pages, last.rows.len(), last.total), (1, 2, 1, 3));
    for other in [ListQuery { my_vote: true, ..q.clone() }, ListQuery { filter: Some(Tile::Waiting), ..q.clone() }] {
        assert_eq!(w.list("a", &other).picks, Some(all));
    }
    let out = w.list("a", &ListQuery { direction: Some(Direction::Out), ..q.clone() });
    assert_eq!((out.picks, out.rows[0].id.as_str()), (Some(Picks::default()), note.as_str()));
    let one = w.list("a", &ListQuery { search: "text 3".into(), ..q.clone() });
    assert_eq!(one.picks, Some(Picks { mine: 1, my_vote: 1, no_answer: 1, ..Picks::default() }));
    let none = w.list("a", &ListQuery { key: Some("of nobody".into()), ..q });
    assert_eq!(none.picks, Some(Picks::default()));
}

/// The counts add up to the list.
#[test]
fn an_ended_row_is_counted() {
    let mut w = World::serving(&ABC);
    w.take_in("a", "one");
    let id = w.take_in("a", "two");
    w.run(6);
    w.request_call("a", ExternalAsk::Cancel { id: x(&id) });
    w.run(6);
    assert_eq!(w.state("a", &id), ItemState::Withdrawn);
    let v = w.list("a", &ListQuery::default());
    assert_eq!((v.tiles, v.total), (Tiles { waiting: 1, ended: 1, ..Tiles::default() }, 2));
}

/// The same through the one door every frontend uses.
#[test]
fn the_commands_are_wired() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    let (key, id_of_key) = (KeyText(w.key.to_text().to_string()), w.key.id().to_string());
    let st = w.st("a");
    let check = st.dispatch(Command::ConsulateExternal(ExternalCall { key, ask: ExternalAsk::Check, scope: None }));
    let Ok(Reply::ConsulateExternal { result }) = check else { panic!("{check:?}") };
    assert_eq!(*result, Ok(ExternalAnswer::Checked { max_bytes: 65_536, key: id_of_key }));
    assert!(matches!(st.dispatch(Command::ConsulateRead { id: id.clone() }), Ok(Reply::ConsulateItem(_))));
    assert!(matches!(st.dispatch(Command::ConsulateList { query: ListQuery::default() }), Ok(Reply::ConsulateList(_))));
    assert!(matches!(st.dispatch(Command::ConsulateDiscard { request: id }), Ok(Reply::Proposed { .. })));
}

/// The listener's port is open for one opening of one republic; a call from
/// before is not answered by the next.
#[test]
fn the_door_opens_for_the_open_republic_only() {
    let mut w = World::serving(&ABC);
    let key = KeyText(w.key.to_text().to_string());
    let st = w.st("a");
    let door = |st: &mut State| {
        st.publish_door();
        st.door.borrow().clone()
    };
    assert_eq!(door(st).open, None, "off in the settings");
    st.session.settings.consulate_rest = true;
    st.chain.consulate_ready_override = Some(false);
    assert_eq!(door(st).open, None, "not in this build");
    st.chain.consulate_ready_override = Some(true);
    let open = door(st);
    assert_eq!((open.rest, open.mcp, open.open), (true, false, Some(st.net_scope)));
    let ask = |st: &mut State, scope| {
        let call = ExternalCall { key: key.clone(), ask: ExternalAsk::Queue, scope };
        match st.cmd_consulate_external(&call).expect("a reply") {
            Reply::ConsulateExternal { result } => result.map(drop).map_err(|e| e.code),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(ask(st, open.open), Ok(()));
    st.net_scope += 1;
    assert_eq!(ask(st, open.open), Err(Code::Busy));
    let mut watched = st.door.subscribe();
    assert_ne!(door(st), open);
    assert!(watched.has_changed().expect("held"));
    watched.mark_unchanged();
    door(st);
    assert!(!watched.has_changed().expect("held"), "told once");
    let active = st.active.take();
    assert_eq!(door(st).open, None, "no republic open");
    st.active = active;
}

/// In both directions: alone it is no content, beside a text it is absent.
#[test]
fn a_json_null_is_nothing_sent() {
    let mut w = World::serving(&ABC);
    let ask = |text: Option<&str>| ExternalAsk::Submit {
        idempotency_key: x("one"),
        text: text.map(x),
        json: Some(x(" null ")),
        about: None,
        files: Vec::new(),
    };
    let refused = w.call("a", ask(None)).expect_err("nothing sent");
    assert_eq!((refused.code, refused.message.as_str()), (Code::BadRequest, "text or json is required"));
    let (s, created) = w.request_call("a", ask(Some("t")));
    assert!(created);
    assert_eq!(w.read("a", &s.id).row.external.map(|e| (e.text, e.json)), Some((Some("t".to_string()), None)));
    let (again, created) = w.request_call("a", submission("one", "t"));
    assert_eq!((again.id, created), (s.id.clone(), false), "the same content");

    let null = || Some("null".to_string());
    let nothing = "consulate: text or json is required";
    let key = w.key.id().to_string();
    assert_eq!(refusal(w.st("a").cmd_consulate_answer(s.id.clone(), Role::Answer, None, null(), vec![])), nothing);
    assert_eq!(refusal(w.st("a").cmd_consulate_send(key, None, None, null(), vec![])), nothing);
    let put = w.st("a").cmd_consulate_answer(s.id.clone(), Role::Answer, Some("yes".into()), null(), vec![]);
    assert!(matches!(put, Ok(Reply::Proposed { .. })), "{put:?}");
    let version = w.read("a", &s.id).versions[0].clone();
    assert_eq!((version.text.as_deref(), version.json), (Some("yes"), None));
}

/// A draft, a foreign and an unknown message are refused alike.
#[test]
fn a_client_can_only_reply_to_a_released_message() {
    let mut w = World::serving(&ABC);
    let note = w.write("a", 1);
    w.run(6);
    let reply = || ExternalAsk::Submit {
        idempotency_key: x("re"),
        text: Some(x("reply")),
        json: None,
        about: Some(x(&note)),
        files: Vec::new(),
    };
    let other = ConsulateKey::draw().expect("random");
    w.commit(key_set(&other));
    w.heads(&ABC);
    let to = |id: &str| ExternalAsk::Submit { idempotency_key: x("re"), text: Some(x("reply")), json: None, about: Some(x(id)), files: Vec::new() };
    let draft = w.call("a", reply());
    assert_eq!(code(draft.clone()), Code::NotFound);
    assert_eq!(draft, w.call("a", to(&"77".repeat(32))));
    assert_eq!(draft, w.call_as(&other, "a", reply()));
    w.commit(send(&w, &note));
    w.heads(&["a", "b"]);
    w.run(1);
    assert_eq!(code(w.call("a", reply())), Code::NotFound);
    w.heads(&ABC);
    w.run(1);
    assert_eq!(draft, w.call_as(&other, "a", reply()), "nor once it is out");
    let (first, new) = w.request_call("a", reply());
    assert!(new);
    w.now += RETENTION;
    w.run(3);
    w.heads(&ABC);
    assert!(w.life("a", &note).is_none(), "the message is deleted");
    let (again, new) = w.request_call("a", reply());
    assert_eq!((again.id, new), (first.id, false), "a repeat keeps its answer");
    assert_eq!(code(w.call("a", ExternalAsk::Submit { idempotency_key: x("re2"), text: Some(x("reply")), json: None, about: Some(x(&note)), files: Vec::new() })), Code::NotFound);
}

/// What a client is told is done is on the disk, also when the record came
/// from another seat and its write is still on its way.
#[test]
fn a_repeat_waits_for_the_writer() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut w = World::serving(&ABC);
    let id = w.take_in("b", "one");
    let gone = w.take_in("b", "two");
    w.run(6);
    w.call("b", ExternalAsk::Cancel { id: x(&gone) }).expect("withdrawn");
    w.run(2);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.heads(&ABC);
    w.run(3);
    w.call("b", ExternalAsk::Confirm { id: x(&version) }).expect("confirmed");
    w.run(3);
    for ask in [submission("one", "text"), ExternalAsk::Cancel { id: x(&gone) }, ExternalAsk::Confirm { id: x(&version) }] {
        for dirty in [false, true] {
            let (open, held) = std::sync::mpsc::channel::<()>();
            w.st("a").with_ext(|st, o: &mut Open| {
                assert!(st.ext_write(o, 0), "nothing on its way");
                o.shelf.touch();
                let step = o.shelf.step().expect("serialises");
                let handle = &st.active.as_ref().expect("open").handle;
                o.writing = handle.apply_ext_later(super::BOOK, move || {
                    held.recv().ok();
                    Ok(step.build())
                });
                if dirty {
                    o.shelf.touch();
                }
            });
            w.status("a", &id);
            assert!(w.open("a").writing.is_some(), "a read does not wait");
            let written = std::sync::Arc::new(AtomicBool::new(false));
            let says = written.clone();
            let writer = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                says.store(true, Ordering::SeqCst);
                open.send(()).ok();
            });
            w.call("a", ask.clone()).expect("a repeat");
            assert!(written.load(Ordering::SeqCst), "{ask:?} was answered before the write");
            let o = w.open("a");
            assert!(o.writing.is_none() && !o.shelf.dirty());
            writer.join().expect("ran");
        }
    }
}

#[test]
fn retries_do_not_report_storage_until_the_store_recovers() {
    let mut w = World::serving(&ABC);
    let dir = &w.seats[w.at("a")].dir;
    let (store, aside) = (dir.join("consulate"), dir.join("aside"));
    std::fs::rename(&store, &aside).expect("moved");
    std::fs::write(&store, b"temporarily unavailable").expect("blocked");
    for _ in 0..2 {
        assert_eq!(code(w.call("a", submission("one", "text"))), Code::Busy);
    }
    std::fs::remove_file(&store).expect("unblocked");
    std::fs::rename(&aside, &store).expect("restored");
    w.run(3);
    let (s, _) = w.request_call("a", submission("one", "text"));
    w.restart("a");
    w.run(1);
    assert_eq!(w.status("a", &s.id), Status::Open);
}

#[test]
fn an_answer_is_not_read_from_a_displaced_head_between_beats() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "first");
    let without = w.b.clone();
    w.commit(answer(&w, &id, &version));
    w.heads(&ABC);
    w.run(3);
    assert_eq!(w.queue("a").len(), 1);
    for name in ABC {
        w.st(name).adopt_chain(without.blocks.clone());
    }
    w.b = without;
    w.heads(&ABC);
    let result = w.call("a", ExternalAsk::Result { id: x(&id) });
    assert!(match result {
        Err(_) => true,
        Ok(ExternalAnswer::Result(r)) => r.answer_id.is_none(),
        _ => false,
    });
}

mod bounds;
mod door_files;

/// An answer to a request that was just decided is refused before it is kept.
#[test]
fn a_late_answer_leaves_no_content() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let key = w.key.id().to_string();
    w.commit(json!({ "op": "discard", "request": id, "key": key }));
    let had = w.open("a").shelf.root(&hash_of(&id)).expect("held").records().count();
    let late = w.st("a").cmd_consulate_answer(id.clone(), Role::Answer, Some("yes".into()), None, vec![]);
    assert!(late.is_err());
    assert_eq!(w.open("a").shelf.root(&hash_of(&id)).expect("held").records().count(), had);
}
