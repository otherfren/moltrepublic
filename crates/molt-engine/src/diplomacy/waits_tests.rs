// SPDX-License-Identifier: GPL-3.0-or-later

//! A wait that is meant is said, with who and how long as far as that is known.

use molt_core::diplomacy::{Folder, MessageState, WaitReason, WaitView, DIPLOMACY_FEATURE};
use molt_core::Event;
use serde_json::json;

use super::contact_tests::{connected, Dao};
use super::drive_tests::{runtime, Desk};
use super::message_tests::{rows_of, say, talk};
use crate::wallet_run::tests::finalize;
use crate::State;

type Said = (WaitReason, Vec<String>, Option<u64>);

fn said(st: &State) -> Vec<Said> {
    st.dip_waits().into_iter().map(|WaitView { why, seats, secs }| (why, seats, secs)).collect()
}

fn one(st: &State) -> Said {
    let mut all = said(st);
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn names(seats: &[&str]) -> Vec<String> {
    seats.iter().map(|s| s.to_string()).collect()
}

fn shows_head(st: &mut State, seat: &str) {
    st.chain.head_reports += 1;
    st.chain.peer_head_n.insert(seat.into(), st.chain.head_reports);
}

#[test]
fn a_seat_says_why_it_signs_nothing_after_a_start() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    assert_eq!(said(&a.d.seats[2].0), []);
    a.d.unsure = vec![2];
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.reopen_seat(2);
    a.pass(20);
    let (why, seats, secs) = one(&a.d.seats[2].0);
    assert_eq!((why, seats), (WaitReason::Heads, names(&["a", "b"])));
    let first = secs.expect("a relay is there");
    assert!((570..=600).contains(&first), "{first}");
    assert!(a.d.seats[2].0.dao_chain_waits());

    shows_head(&mut a.d.seats[2].0, "a");
    a.pass(300);
    assert_eq!(one(&a.d.seats[2].0), (WaitReason::Heads, names(&["b"]), Some(first - 300)));

    // the time stands still without a relay
    a.d.seats[2].0.dao.deaf = true;
    a.pass(20);
    assert_eq!(one(&a.d.seats[2].0), (WaitReason::Relay, vec![], None));
    a.d.seats[2].0.dao.deaf = false;
    a.pass(300);
    assert_eq!(said(&a.d.seats[2].0), []);
    assert!(!a.d.seats[2].0.dao_chain_waits());
}

/// After an outage the wait lasts a round of beacons more, and says so.
#[test]
fn an_outage_late_in_the_wait_is_counted_in() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.d.unsure = vec![2];
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.reopen_seat(2);
    a.pass(550);
    a.d.seats[2].0.dao.deaf = true;
    a.pass(400);
    a.d.seats[2].0.dao.deaf = false;
    a.pass(80);
    let left = one(&a.d.seats[2].0).2.expect("a relay is there");
    assert!(left > 20, "{left}");
    a.pass(left - 10);
    assert_eq!(one(&a.d.seats[2].0).2, Some(10));
    a.pass(10);
    assert_eq!(said(&a.d.seats[2].0), []);
    assert!(!a.d.seats[2].0.dao_chain_waits());
}

#[test]
fn a_longer_chain_and_an_open_fork_are_named() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let head = a.d.b.blocks.last().expect("tip").height;
    a.seat().chain.peer_heights.extend([("b".to_string(), head + 2)]);
    a.pass(10);
    assert_eq!(one(a.seat()), (WaitReason::Behind, names(&["b"]), None));
    a.pass(620);
    assert!(!a.seat().dao_chain_waits());
    assert_eq!(said(a.seat()), [], "one seat's word holds nothing up for long");
    let since_height = head;
    a.seat().chain.diverged.insert("c".into(), molt_core::ChainDivergence { peer: "c".into(), since_height, seen_ts: 0 });
    assert_eq!(one(a.seat()), (WaitReason::Fork, names(&["c"]), None));
}

/// Nobody is told of a wait where nothing would be signed anyway.
#[test]
fn a_paused_dao_waits_for_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.mode("paused");
    a.d.unsure = vec![0];
    a.seat().chain.peer_head_n.clear();
    a.d.reopen_seat(0);
    a.pass(20);
    assert!(a.seat().dao_chain_waits());
    assert_eq!(said(a.seat()), []);
}

#[test]
fn a_new_key_says_whom_it_waits_for() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    let sk = d.seats[2].0.identity_sk.take();
    d.reopen_seat(2);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.pass(1);
    assert_eq!(one(&d.seats[0].0), (WaitReason::KeyFinal, names(&["b", "c"]), None));
    let st = &mut d.seats[0].0;
    let head = st.chain.blocks.last().expect("a block").clone();
    let id = st.block_id_of(&head);
    st.chain.peer_on_branch.insert("b".into(), (1, head.height, id, 0));
    d.pass(1);
    assert_eq!(one(&d.seats[0].0), (WaitReason::KeyFinal, names(&["c"]), None));

    // the first seat begins; the second has just started and asks around first
    d.all(finalize);
    d.pass(1);
    assert_eq!(one(&d.seats[0].0), (WaitReason::KeySeats, names(&["b", "c"]), None));
    let (why, seats, secs) = one(&d.seats[1].0);
    assert_eq!((why, seats), (WaitReason::KeyStart, names(&["c"])));
    let secs = secs.expect("a relay is there");
    assert!((280..=300).contains(&secs), "{secs}");
    d.pass(secs - 1);
    assert_eq!(one(&d.seats[1].0), (WaitReason::KeyStart, names(&["c"]), Some(1)));
    d.pass(1);
    for i in [0, 1] {
        assert_eq!(one(&d.seats[i].0), (WaitReason::KeySeats, names(&["c"]), None));
    }
    d.seats[0].0.dao.deaf = true;
    d.pass(1);
    assert_eq!(one(&d.seats[0].0), (WaitReason::Relay, vec![], None));
    d.seats[0].0.dao.deaf = false;

    d.seats[2].0.identity_sk = sk;
    d.pass(400);
    d.pass(400);
    assert!(d.seats.iter().all(|(st, _)| said(st).is_empty()), "every step is done");
    let (id, record) = d.record();
    d.commit(id, record);
    d.pass(1);
    assert_eq!(one(&d.seats[0].0), (WaitReason::KeyFinal, names(&["b", "c"]), None));
    d.all(finalize);
    d.pass(1);
    assert_eq!(said(&d.seats[0].0), []);
}

/// A message signed by nobody says why: for now, or for good.
#[test]
fn a_message_says_what_it_waits_for() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let early = say(&mut b, "early");
    b.d.unsure = vec![0, 1, 2];
    b.d.all(|st| st.chain.peer_head_n.clear());
    b.d.reopen();
    b.pass(20);
    let of = |b: &Dao, id: &str| {
        let row = rows_of(b, 0, Folder::Outbox).into_iter().find(|r| r.id == id).expect("listed");
        (row.state, row.waits.iter().map(|w| w.why).collect::<Vec<_>>())
    };
    assert_eq!(of(&b, &early), (MessageState::Signing, vec![WaitReason::Heads]));
    b.d.unsure.clear();
    talk(&mut a, &mut b, 3);
    assert_eq!(of(&b, &early), (MessageState::Delivered, vec![]));

    let late = say(&mut b, "late");
    b.decide(json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    b.d.pass(400);
    b.d.pass(400);
    let set = b.seat().proposals.values().find(|p| p.payload["op"] == "key_set" && p.payload["gen"] == 2).expect("put up").payload.clone();
    b.decide(set);
    b.pass(300);
    assert_eq!(of(&b, &late), (MessageState::Signing, vec![WaitReason::Relink]));
    let peer = b.view().contacts[0].peer.clone();
    b.decide(json!({ "op": "separate", "peer": peer, "history": "keep" }));
    b.pass(60);
    assert_eq!(of(&b, &late), (MessageState::Cancelled, vec![]));
}

/// The window reads again when a wait begins, ends, or has a minute less.
#[test]
fn a_wait_is_told_when_it_changes() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.d.unsure = vec![2];
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.reopen_seat(2);
    a.pass(20);
    let told = |a: &mut Dao, secs: u64| {
        let mut rx = a.d.seats[2].0.subscribe_events();
        a.pass(secs);
        std::iter::from_fn(|| rx.try_recv().ok()).filter(|e| matches!(e, Event::SessionChanged { .. })).count()
    };
    let minutes = told(&mut a, 120);
    assert_eq!(minutes, 2);
    a.pass(500);
    assert_eq!(said(&a.d.seats[2].0), []);
    assert_eq!(told(&mut a, 120), 0);
}
