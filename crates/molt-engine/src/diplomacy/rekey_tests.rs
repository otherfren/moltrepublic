// SPDX-License-Identifier: GPL-3.0-or-later

//! What both DAOs of a connection have to agree on after it began: the size
//! limit, and a new key.

use molt_core::diplomacy::{
    fingerprint, Contact, ContactState, ContactView, DiplomacyRefusal, Folder, MessageState, Said, Statement, LIMIT_DEFAULT,
};
use molt_core::ext_store::{DipRecord, ExtText, Inbound};
use serde_json::{json, Value};

use super::contact_tests::{connected, refusal, said, Dao};
use super::drive_tests::runtime;
use super::message_tests::{peer, rows_of, say, state, talk};

const DAY: u64 = 86_400;

impl crate::State {
    fn conn_of(&self, c: &Contact) -> Option<String> {
        self.dip_conn(self.dip.ext.open.as_ref().expect("open"), c)
    }
}

fn contact(d: &mut Dao) -> ContactView {
    d.view().contacts.remove(0)
}

fn card(d: &mut Dao, op: &str) -> Value {
    let all = d.seat().proposals.iter().filter(|(_, p)| p.payload["op"] == op);
    all.max_by_key(|(id, _)| **id).expect("put up").1.payload.clone()
}

fn vote_limit(d: &mut Dao, bytes: u32) {
    let to = peer(d);
    d.seat().cmd_diplomacy_limit(to, bytes).expect("put up");
    let vote = card(d, "limit");
    d.decide(vote);
}

fn renew(d: &mut Dao, gen: u32) {
    d.decide(json!({ "op": "key_init", "gen": gen, "reason": "planned" }));
    d.d.pass(400);
    d.d.pass(400);
    let set = d.seat().proposals.values().find(|p| p.payload["op"] == "key_set" && p.payload["gen"] == gen);
    let set = set.expect("put up").payload.clone();
    d.decide(set);
    // the card of the new key
    d.pass(300);
}

fn delivers(from: &mut Dao, to: &mut Dao, text: &str) {
    let id = say(from, text);
    talk(from, to, 3);
    assert_eq!(state(from, &id), MessageState::Delivered, "{text}");
}

/// Votes on the partner's new key as the member sees it.
fn verify(d: &mut Dao) {
    let c = contact(d);
    assert_eq!(c.state, ContactState::VerifyAgain);
    let new = c.new_fingerprint.expect("to compare");
    assert_ne!(new, c.fingerprint);
    let of = |fp: &str, d: &mut Dao| d.seat().cmd_diplomacy_contact_propose(&c.peer, fp, Vec::new());
    assert_eq!(refusal(of(&c.fingerprint, d)), DiplomacyRefusal::Fingerprint, "the one of the old key");
    of(&new, d).expect("put up");
    let vote = card(d, "contact");
    d.decide(vote);
}

#[test]
fn a_limit_holds_once_both_voted_for_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    vote_limit(&mut a, 2_000);
    talk(&mut a, &mut b, 2);
    let c = contact(&mut b);
    assert_eq!((c.limit, c.limit_ours, c.limit_theirs), (LIMIT_DEFAULT, None, Some(2_000)));
    let c = contact(&mut a);
    assert_eq!((c.limit, c.limit_ours, c.limit_theirs), (LIMIT_DEFAULT, Some(2_000), None));
    say(&mut b, &"x".repeat(3_000));
    talk(&mut a, &mut b, 2);
    assert_eq!(rows_of(&a, 0, Folder::Inbox).len(), 1, "not agreed yet");

    vote_limit(&mut b, 2_000);
    talk(&mut a, &mut b, 2);
    for d in [&mut a, &mut b] {
        let c = contact(d);
        assert_eq!((c.limit, c.limit_ours, c.limit_theirs), (2_000, None, None));
        let to = peer(d);
        let long = d.seat().cmd_diplomacy_message(to.clone(), Some(ExtText("x".repeat(2_001))), None, None);
        assert_eq!(refusal(long), DiplomacyRefusal::OverLimit(2_000));
        assert_eq!(refusal(d.seat().cmd_diplomacy_limit(to, 2_000)), DiplomacyRefusal::NoChange);
    }
    // each said it once, and hears no more of it
    (a.out, b.out) = (Vec::new(), Vec::new());
    a.pass_by(DAY, 60, 1);
    let kinds: Vec<_> = a.out.iter().flat_map(said).map(|s| s.said().tag()).collect();
    assert!(!kinds.contains(&"molt-dip-limit-v1"), "{kinds:?}");
}

/// A member signs only for the numbers it sees itself.
#[test]
fn a_limit_on_old_numbers_is_not_signed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let to = peer(&mut a);
    a.seat().cmd_diplomacy_limit(to, 2_000).expect("put up");
    let vote = card(&mut a, "limit");
    assert_eq!(a.seat().dip_unseen(&vote), None);
    vote_limit(&mut b, 3_000);
    talk(&mut a, &mut b, 2);
    assert_eq!(a.seat().dip_unseen(&vote), Some(DiplomacyRefusal::LimitMoved));
}

#[test]
fn a_partner_key_waits_for_our_vote() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let before = say(&mut b, "before");
    talk(&mut a, &mut b, 2);
    let old = contact(&mut a).fingerprint;
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    // nothing has changed for either
    delivers(&mut a, &mut b, "meanwhile");
    delivers(&mut b, &mut a, "meanwhile");
    assert_eq!(b.d.held(), [2; 3]);
    let c = contact(&mut a);
    let key = b.seat().dao.key().expect("a key").1.to_string();
    let ours = a.seat().dao.key().expect("a key").1.to_string();
    assert_eq!((c.state, c.fingerprint.as_str()), (ContactState::VerifyAgain, old.as_str()));
    assert_eq!(c.new_fingerprint, Some(fingerprint(&ours, &key)));
    // a key nobody told this seat of gets no signature
    let mut other = serde_json::to_value(&a.seat().dip_contacts()[0].1).expect("json");
    (other["op"], other["rev"], other["pk"]) = (json!("contact"), json!(2), json!("ab".repeat(32)));
    assert_eq!(a.seat().dip_unseen(&other), Some(DiplomacyRefusal::StoreBehind));

    verify(&mut a);
    talk(&mut a, &mut b, 4);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Active, ContactState::Active));
    assert_eq!(contact(&mut a).fingerprint, contact(&mut b).fingerprint);
    delivers(&mut a, &mut b, "after");
    delivers(&mut b, &mut a, "after");
    let texts: Vec<_> = rows_of(&a, 1, Folder::Inbox).into_iter().map(|r| r.external.expect("theirs").text.expect("text").0).collect();
    assert_eq!(texts, ["after", "meanwhile", "before"]);
    assert_eq!(state(&b, &before), MessageState::Delivered);
    // the old key ends some time after the change, however often the cards
    // change meanwhile
    let c = a.seat().dip_contacts()[0].1.clone();
    let old_key = b.seat().dip_group().keys[0].1.clone();
    let end = Statement::new(&old_key, Some(&ours), a.seat().conn_of(&c).as_deref(), Said::Separate).expect("a notice");
    let heard = |a: &mut Dao| {
        let now = a.d.now;
        let st = a.seat();
        st.dip_heard(st.dip.ext.open.as_ref().expect("open"), &c, &end, now)
    };
    assert!(heard(&mut a));
    for i in 2..5 {
        a.d.now += 5 * DAY;
        b.d.now += 5 * DAY;
        a.decide(json!({ "op": "profile", "rev": i, "name": format!("Ada {i}"), "desc": "", "logo": false }));
        b.decide(json!({ "op": "profile", "rev": i, "name": format!("Ben {i}"), "desc": "", "logo": false }));
        a.pass(300);
        b.pass(300);
        talk(&mut a, &mut b, 3);
    }
    assert!(!heard(&mut a));
    assert_eq!(b.d.held(), [1; 3]);
}

#[test]
fn both_can_renew_at_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut a, 2);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    verify(&mut a);
    verify(&mut b);
    talk(&mut a, &mut b, 6);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Active, ContactState::Active));
    let fp = contact(&mut a).fingerprint;
    assert_eq!(fp, contact(&mut b).fingerprint);
    let keys = [&mut a, &mut b].map(|d| d.seat().dao.key().expect("a key").1.to_string());
    assert_eq!(fp, fingerprint(&keys[0], &keys[1]));
    // whoever has the partner's old key moves us back to no key of ours
    let old = [&mut a, &mut b].map(|d| d.seat().dip_group().keys[0].1.clone());
    let c = a.seat().dip_contacts()[0].1.clone();
    let conn = a.seat().conn_of(&c);
    let nonce = b.seat().dip_contacts()[0].1.nonce.clone();
    let said = Said::Confirm { rev: u32::MAX, nonce, peer_nonce: Some(c.nonce.clone()), card: "0".repeat(64) };
    let late = Statement::new(&old[1], Some(&old[0]), conn.as_deref(), said).expect("a confirm");
    let st = a.seat();
    st.with_ext::<super::Diplomacy, _>(|st, o| {
        let rec = Inbound { stmt: hex::encode(late.to_bytes()), sig: "0".repeat(128), new_sig: None, text: None, json: None };
        o.shelf.open_root(DipRecord::Inbound(rec), "a", "", 3, true).expect("room");
        assert_eq!(st.dip_key_for(o, &c).map(|(_, k)| k).as_ref(), Some(&keys[0]));
    });
    delivers(&mut a, &mut b, "after");
    delivers(&mut b, &mut a, "after");
}

/// What was signed before the change arrives after it, once.
#[test]
fn a_message_under_way_survives_the_change() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    let (x, y) = (say(&mut a, "from a"), say(&mut b, "from b"));
    a.pass(70);
    b.pass(70);
    (a.out, b.out) = (Vec::new(), Vec::new());
    verify(&mut a);
    a.pass_by(8 * 3_600, 30, 1);
    b.pass_by(8 * 3_600, 30, 1);
    talk(&mut a, &mut b, 4);
    a.pass_by(8 * 3_600, 30, 1);
    b.pass_by(8 * 3_600, 30, 1);
    talk(&mut a, &mut b, 4);
    assert_eq!((state(&a, &x), state(&b, &y)), (MessageState::Delivered, MessageState::Delivered));
    assert!((0..3).all(|s| rows_of(&a, s, Folder::Inbox).len() == 1 && rows_of(&b, s, Folder::Inbox).len() == 1));
}

/// An old key given up as compromised tells nobody of the new one.
#[test]
fn a_compromised_key_needs_a_new_link() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    b.decide(json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    b.d.pass(400);
    b.d.pass(400);
    let set = b.seat().proposals.values().find(|p| p.payload["op"] == "key_set" && p.payload["gen"] == 2).expect("put up").payload.clone();
    b.decide(set);
    b.pass(300);
    assert_eq!(contact(&mut b).state, ContactState::Relink);
    b.out.clear();
    b.pass(900);
    let from: Vec<_> = b.out.iter().flat_map(said).map(|s| s.said().tag()).collect();
    assert!(from.is_empty(), "{from:?}");
}
