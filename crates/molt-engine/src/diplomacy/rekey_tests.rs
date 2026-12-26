// SPDX-License-Identifier: GPL-3.0-or-later

//! What both DAOs of a connection have to agree on after it began: the size
//! limit, and a new key.

use std::collections::BTreeMap;

use molt_core::wake::{PartnerNews, WakeAction};
use molt_core::diplomacy::{
    fingerprint, Contact, ContactState, ContactView, DiplomacyRefusal, DraftView, Folder, History, MessageState, Said, Statement, WaitReason, LIMIT_DEFAULT,
};
use molt_core::ext_store::{content_digest, DipRecord, ExtText, Inbound, Invite, MemberSecret};
use molt_core::vault::SecretBytes;
use molt_core::Reply;
use molt_daokey::{aggregate, commit, seal, KeyShare, Package};
use rand_chacha::rand_core::SeedableRng;
use serde_json::{json, Value};

use super::book::End;
use super::contact_tests::{connected, find, next_key, refusal, said, Dao};
use super::drive_tests::{runtime, store_dir};
use super::group::{Ended, Party};
use super::message_tests::{peer, put_up, rows_of, say, state, talk};
use super::review_tests::hand;
use crate::chain::test_support::Builder;
use crate::wallet_run::tests::finalize;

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
    let all = d.seat().proposals.iter().filter(|(_, p)| p.payload["op"] == "limit");
    let vote = all.max_by_key(|(id, _)| **id).expect("put up").1.payload.clone();
    d.decide(vote);
}

/// The members choose the branch `chain`.
fn choose(d: &mut Dao, chain: Builder) {
    d.d.b = chain;
    let chosen = d.d.b.blocks.clone();
    d.d.all(|st| {
        // the desk's relays are in no block
        let relays = st.chain.member_relays.clone();
        st.adopt_chain(chosen.clone());
        st.chain.member_relays = relays;
    });
}

pub(super) fn renew(d: &mut Dao, gen: u32) {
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

/// What each shows of the other is what the other shows of itself.
fn reads_out(a: &mut Dao, b: &mut Dao) {
    assert_eq!(Some(contact(a).fingerprint), b.view().own_fingerprint);
    assert_eq!(Some(contact(b).fingerprint), a.view().own_fingerprint);
}

/// Votes on the partner's new key as the member sees it.
pub(super) fn verify(d: &mut Dao) {
    let c = contact(d);
    assert_eq!(c.state, ContactState::VerifyAgain);
    let new = c.new_fingerprints.last().expect("to compare").clone();
    assert_ne!(new, c.fingerprint);
    let of = |fp: &str, d: &mut Dao| d.seat().cmd_diplomacy_contact_propose(&c.peer, fp, None, Vec::new(), None);
    assert_eq!(refusal(of(&c.fingerprint, d)), DiplomacyRefusal::Fingerprint, "the one of the old key");
    of(&new, d).expect("put up");
    let vote = card(d, "contact");
    d.decide(vote);
}

/// Every seat's share of the oldest key it holds, as a thief copies them.
fn shares_of(d: &Dao) -> Vec<KeyShare> {
    d.d.seats.iter().map(|(st, _)| st.dao_shares().remove(0)).collect()
}

fn forge(shares: &[KeyShare], s: &Statement) -> [u8; 64] {
    let text = s.to_bytes();
    let mut rng = rand_chacha::ChaCha20Rng::from_entropy();
    let (mut nonces, mut commits) = (Vec::new(), BTreeMap::new());
    for k in &shares[..2] {
        let (nonce, own) = commit(k, [3; 32], &text, &mut rng).expect("commits");
        nonces.push((k, nonce));
        commits.insert(k.seat(), own);
    }
    let package = Package::new(&commits).expect("package");
    let signed = nonces.into_iter().map(|(k, n)| (k.seat(), n.sign(k, &text, &package).expect("share"))).collect();
    *aggregate(shares[0].group(), &text, &package, &signed).expect("signature").as_bytes()
}

fn conn(d: &mut Dao) -> String {
    let st = d.seat();
    let c = st.dip_contacts()[0].1.clone();
    st.dip_conn(st.dip.ext.open.as_ref().expect("open"), &c).expect("connected")
}

/// `from`'s newest or an older key as a statement's signer.
fn says(d: &mut Dao, from: &str, said: Said) -> Statement {
    let conn = conn(d);
    let to = d.seat().dao.key().expect("a key").1.to_string();
    Statement::new(from, Some(&to), Some(&conn), said).expect("a statement")
}

fn key_hex(shares: &[KeyShare]) -> String {
    hex::encode(shares[0].group().key())
}

fn new_key(i: u8) -> (impl Fn(&[u8]) -> String, String) {
    let (sk, pk) = molt_storage::derive_identity_key(&[i; 32], "review");
    (move |m: &[u8]| molt_storage::identity_sign(&sk, m), pk)
}

fn mail(d: &mut Dao, s: &Statement, sig: [u8; 64], second: Option<String>, text: &str) {
    let second = second.map(|s| {
        let mut out = [0; 64];
        hex::decode_to_slice(s, &mut out).expect("hex");
        out
    });
    let e = seal::Envelope { statement: s.to_bytes(), signature: sig, text: text.as_bytes().to_vec(), json: Vec::new(), second };
    let to = peer(d);
    d.seat().cmd_net_dip_mail(&to, &SecretBytes(e.encode().expect("fits").to_vec()), None).expect("ack");
}

/// A dishonest seat of `d` sends it to the others, whatever its own store says.
fn hand_on(d: &mut Dao, s: &Statement, sig: [u8; 64], second: Option<String>) {
    let now = d.d.now;
    let st = &d.d.seats[1].0;
    let (by, arrival) = (st.member(), st.dip_arrival(s.digest(), None, now).expect("a seat"));
    let i = Inbound { stmt: hex::encode(s.to_bytes()), sig: hex::encode(sig), new_sig: second, text: None, json: None, files: Vec::new(), key: None };
    for seat in [0, 2] {
        for rec in [DipRecord::Inbound(i.clone()), DipRecord::Arrival(arrival.clone())] {
            hand(&mut d.d.seats[seat].0, &by, &rec);
        }
    }
    d.pass(60);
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
    assert_eq!((c.limit, c.limit_ours, c.limit_theirs), (Some(LIMIT_DEFAULT), None, Some(2_000)));
    let c = contact(&mut a);
    assert_eq!((c.limit, c.limit_ours, c.limit_theirs), (Some(LIMIT_DEFAULT), Some(2_000), None));
    say(&mut b, &"x".repeat(3_000));
    talk(&mut a, &mut b, 2);
    assert_eq!(rows_of(&a, 0, Folder::Inbox).len(), 1, "not agreed yet");

    vote_limit(&mut b, 2_000);
    talk(&mut a, &mut b, 2);
    for d in [&mut a, &mut b] {
        let c = contact(d);
        assert_eq!((c.limit, c.limit_ours, c.limit_theirs), (Some(2_000), None, None));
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
    let (old, theirs) = (contact(&mut a).fingerprint, contact(&mut b).fingerprint);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    // nothing has changed for either
    delivers(&mut a, &mut b, "meanwhile");
    delivers(&mut b, &mut a, "meanwhile");
    assert_eq!(contact(&mut b).fingerprint, theirs, "our own renewal changes no partner's number");
    assert_eq!(b.d.held(), [2; 3]);
    assert_eq!((contact(&mut a).knows_old_key, contact(&mut b).knows_old_key), (false, true));
    assert_eq!((contact(&mut a).our_fingerprint, contact(&mut b).our_fingerprint), (None, None), "the new one is to be compared");
    let c = contact(&mut a);
    let key = b.seat().dao.key().expect("a key").1.to_string();
    assert_eq!((c.state, c.fingerprint.as_str()), (ContactState::VerifyAgain, old.as_str()));
    assert_eq!(c.new_fingerprints, [fingerprint(&key)]);
    assert_eq!(c.cards.iter().map(|k| &k.fingerprint).collect::<Vec<_>>(), [&c.new_fingerprints[0]], "a vote takes the new key's card");
    // on `knows_old_key` the older number is no use to the partner any more
    let r = a.seat().cmd_diplomacy_contact_propose(&c.peer, &old, None, Vec::new(), None);
    assert_eq!(refusal(r), DiplomacyRefusal::Fingerprint);
    // a key nobody told this seat of gets no signature
    let mut other = serde_json::to_value(&a.seat().dip_contacts()[0].1).expect("json");
    (other["op"], other["rev"], other["pk"]) = (json!("contact"), json!(2), json!("ab".repeat(32)));
    assert_eq!(a.seat().dip_unseen(&other), Some(DiplomacyRefusal::StoreBehind));

    verify(&mut a);
    talk(&mut a, &mut b, 4);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Active, ContactState::Active));
    reads_out(&mut a, &mut b);
    assert!(!contact(&mut b).knows_old_key && contact(&mut b).our_fingerprint.is_none());
    delivers(&mut a, &mut b, "after");
    delivers(&mut b, &mut a, "after");
    let texts: Vec<_> = rows_of(&a, 1, Folder::Inbox).into_iter().map(|r| r.external.expect("theirs").text.expect("text").0).collect();
    assert_eq!(texts, ["after", "meanwhile", "before"]);
    assert_eq!(state(&b, &before), MessageState::Delivered);
    // the old key ends some time after the change, however often the cards
    // change meanwhile
    let c = a.seat().dip_contacts()[0].1.clone();
    let old_key = b.seat().dip_group().keys[0].1.clone();
    let ours = a.seat().dao.key().expect("a key").1.to_string();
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
    assert_eq!(b.d.held(), [2; 3], "a link may still be out");
    b.d.now += 16 * DAY;
    b.pass(1_000);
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
    reads_out(&mut a, &mut b);
    let keys = [&mut a, &mut b].map(|d| d.seat().dao.key().expect("a key").1.to_string());
    // whoever has the partner's old key moves us back to no key of ours
    let old = [&mut a, &mut b].map(|d| d.seat().dip_group().keys[0].1.clone());
    let c = a.seat().dip_contacts()[0].1.clone();
    let conn = a.seat().conn_of(&c);
    let nonce = b.seat().dip_contacts()[0].1.nonce.clone();
    let said = Said::Confirm { rev: u32::MAX, nonce, peer_nonce: Some(c.nonce.clone()), card: "0".repeat(64) };
    let late = Statement::new(&old[1], Some(&old[0]), conn.as_deref(), said).expect("a confirm");
    let st = a.seat();
    st.with_ext::<super::Diplomacy, _>(|st, o| {
        let rec = Inbound { stmt: hex::encode(late.to_bytes()), sig: "0".repeat(128), new_sig: None, text: None, json: None, files: Vec::new(), key: None };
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

/// The partner that has not voted on our new key hears of the end by the old.
#[test]
fn an_end_is_told_with_the_key_the_partner_knows() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut a, 2);
    talk(&mut a, &mut b, 2);
    let to = peer(&mut a);
    a.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    talk(&mut a, &mut b, 4);
    assert_eq!(contact(&mut b).state, ContactState::EndedByPartner);
    a.pass(120);
    assert_eq!(a.d.held(), [2; 3], "a link may still be out");
    a.d.now += 31 * DAY;
    a.pass(1_000);
    assert_eq!(a.d.held(), [1; 3], "all is said");
}

/// A branch choice may take the end back.
#[test]
fn an_end_that_is_not_final_drops_no_share() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut a, 2);
    let before = a.d.b.clone();
    let to = peer(&mut a);
    a.apply(json!({ "op": "separate", "peer": to, "history": "keep" }));
    a.pass(120);
    assert_eq!(a.d.held(), [2; 3]);
    choose(&mut a, before);
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "", "logo": false }));
    talk(&mut a, &mut b, 4);
    verify(&mut b);
    talk(&mut a, &mut b, 6);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Active, ContactState::Active));
    delivers(&mut a, &mut b, "after");
}

/// The partner compares and votes on the key its link names, and hears of the
/// new one afterwards.
#[test]
fn a_link_outlives_a_new_key() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let link = a.link();
    let first = a.view().own_fingerprint;
    assert_eq!(a.view().old_fingerprint, None);
    renew(&mut a, 2);
    assert_eq!(a.d.held(), [2; 3]);
    let v = a.view();
    assert_ne!(v.own_fingerprint, first);
    assert_eq!(v.old_fingerprint, first, "who has the link asks for this one");
    let draft = b.import(&link);
    assert_eq!((Some(&draft.fingerprint), &draft.our_fingerprint), (first.as_ref(), &None));
    let typed = |d: &mut Dao, draft: &DraftView, said: &Option<String>| {
        let r = d.seat().cmd_diplomacy_contact_propose(&draft.draft, said.as_deref().expect("a number"), Some("P".into()), Vec::new(), None);
        r.map(|_| card(d, "contact"))
    };
    assert_eq!(refusal(b.seat().cmd_diplomacy_contact_propose(&draft.draft, &v.own_fingerprint.expect("key"), Some("P".into()), Vec::new(), None)), DiplomacyRefusal::Fingerprint);
    let vote = typed(&mut b, &draft, &first).expect("put up");
    b.decide(vote);
    b.pass(120);
    a.hear(&mut b);
    let draft = a.view().drafts.remove(0);
    assert_eq!(draft.our_fingerprint, first, "what it compared, or compares yet");
    let read_out = b.view().own_fingerprint;
    let vote = typed(&mut a, &draft, &read_out).expect("put up");
    a.decide(vote);
    a.pass(20);
    let c = contact(&mut a);
    assert_eq!((c.our_fingerprint, Some(c.fingerprint)), (first.clone(), read_out));
    assert_eq!((c.state, c.knows_old_key), (ContactState::WaitingPartner, false), "nothing new to compare before both are connected");
    assert_eq!(Some(contact(&mut b).fingerprint), first);
    talk(&mut a, &mut b, 6);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Active, ContactState::VerifyAgain));
    let c = contact(&mut a);
    assert_eq!((c.our_fingerprint, c.knows_old_key), (None, true));
    assert_eq!(a.view().old_fingerprint, None, "the link is used");
    assert_eq!(contact(&mut b).new_fingerprints, [a.view().own_fingerprint.expect("key")]);
    verify(&mut b);
    talk(&mut a, &mut b, 4);
    reads_out(&mut a, &mut b);
    assert_eq!(contact(&mut a).our_fingerprint, None);
    delivers(&mut a, &mut b, "after");
}

/// No longer than it works, and not beside a new one.
#[test]
fn a_link_of_an_old_key_ends() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.link();
    renew(&mut a, 2);
    assert_eq!((a.view().links, a.d.held()), (1, vec![2; 3]));
    // a seat makes one with the old key
    a.d.now += DAY;
    a.pass(60);
    let (now, old) = (a.d.now, a.seat().dip_group().keys[0].1.clone());
    let st = &mut a.d.seats[1].0;
    let mut i = Invite { token: MemberSecret("5e".repeat(32)), card: None, key: Some(old), by: st.member(), at: now, sig: String::new() };
    i.sig = molt_storage::identity_sign(st.identity_sk.as_ref().expect("key"), &i.signed_bytes(&st.republic_id()));
    assert!(st.ext_put::<super::Diplomacy>(vec![DipRecord::Invite(i)]).is_err());
    a.d.now += 30 * DAY;
    a.pass(120);
    assert_eq!((a.view().links, a.d.held()), (0, vec![1; 3]));

    a.link();
    assert_eq!(a.view().links, 1);
    a.apply(json!({ "op": "key_init", "gen": 3, "reason": "compromise" }));
    assert_eq!(a.view().links, 0, "at once");
    a.d.all(finalize);
    a.pass(120);
    let left = |st: &crate::State| st.dip.ext.open.as_ref().expect("open").shelf.index().links.len();
    assert!(a.d.seats.iter().all(|(st, _)| left(st) == 0));
}

/// The partner votes on the key we read out to it.
#[test]
fn a_partner_not_heard_yet_gets_the_new_key() {
    let rt = runtime();
    let _guard = rt.enter();
    for old in [false, true] {
        let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
        let draft = b.import(&a.link());
        let vote = b.propose(&draft);
        b.decide(vote);
        b.pass(120);
        b.out.clear();
        renew(&mut b, 2);
        b.pass_by(8 * 3_600, 30, 1);
        a.hear(&mut b);
        let v = a.view();
        let read_out = b.view().own_fingerprint.expect("key");
        // it has met both, and may ask for either
        let asks = v.drafts.iter().map(|d| Some(&d.fingerprint)).filter(|f| *f != Some(&read_out));
        assert!(asks.eq(contact(&mut b).our_fingerprint.iter().map(Some)));
        let draft = v.drafts.iter().find(|d| (d.fingerprint == read_out) != old);
        let Some(draft) = draft else { continue };
        let vote = a.propose(draft);
        a.decide(vote);
        talk(&mut a, &mut b, 6);
        let now = if old { ContactState::VerifyAgain } else { ContactState::Active };
        assert_eq!((contact(&mut a).state, contact(&mut b).state), (now, ContactState::Active));
        if !old {
            reads_out(&mut a, &mut b);
        }
    }
}

fn hellos(d: &mut Dao) -> usize {
    let is = |w: &WakeAction| matches!(w, WakeAction::Partner { news: PartnerNews::Hello, .. });
    d.seat().partner_news().iter().filter(|(_, w)| is(w)).count()
}

fn end(d: &mut Dao) {
    let to = peer(d);
    // the cards of the votes the desk's blocks decided
    d.d.all(|st| st.proposals.clear());
    d.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    d.pass(60);
}

/// An end lists nothing, whatever keys the partner had. Its next link does.
#[test]
fn an_ended_partner_is_no_draft_until_its_next_link() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    verify(&mut a);
    talk(&mut a, &mut b, 4);
    assert_eq!((a.view().drafts.len(), hellos(&mut a)), (0, 0), "connected");
    end(&mut a);
    assert_eq!((a.view().drafts.len(), hellos(&mut a)), (0, 0), "ended");
    talk(&mut a, &mut b, 3);
    assert_eq!((a.view().drafts, hellos(&mut a)), (vec![], 0), "told");

    let link = a.link();
    end(&mut b);
    let draft = b.import(&link);
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(120);
    a.hear(&mut b);
    let drafts = a.view().drafts;
    assert_eq!((drafts.len(), hellos(&mut a)), (1, 1), "by the new link");
    assert_eq!(Some(&drafts[0].fingerprint), b.view().own_fingerprint.as_ref());
    let vote = a.propose(&drafts[0]);
    a.decide(vote);
    talk(&mut a, &mut b, 3);
    assert_eq!((a.view().drafts, hellos(&mut a)), (vec![], 0), "connected anew");
    delivers(&mut a, &mut b, "anew");
}

/// The way on is said, not only that the key is taken.
#[test]
fn a_link_of_a_partner_that_ended_says_what_to_do() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let import = |a: &mut Dao, b: &mut Dao| refusal(b.seat().cmd_diplomacy_link_import(&a.link())).to_string();
    assert_eq!(import(&mut a, &mut b), "key already in use");
    end(&mut a);
    talk(&mut a, &mut b, 3);
    let why = import(&mut a, &mut b);
    assert!(why.contains("end it here first"), "{why}");
    end(&mut b);
    b.import(&a.link());
}

/// The link of a contact that never answered is still open when we end it.
#[test]
fn an_unanswered_contact_we_end_is_no_draft_again() {
    let rt = runtime();
    let _guard = rt.enter();
    for signed in [true, false] {
        let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
        let draft = b.import(&a.link());
        assert_eq!(b.view().drafts.len(), 1);
        let vote = b.propose(&draft);
        // the block of the vote itself
        let id = *b.seat().proposals.iter().find(|(_, p)| p.payload == vote).expect("put up").0;
        // the log stamps with the clock of the machine
        let now = b.d.now;
        b.seat().wake.proposed_at.insert(id, now);
        b.d.commit(id, vote);
        if signed {
            b.d.all(finalize);
            b.pass(120);
        }
        end(&mut b);
        assert_eq!(b.view().drafts, vec![], "signed: {signed}");
        (a.d.now, b.d.now) = (now + 1_000, now + 1_000);
        b.import(&a.link());
        assert_eq!(b.view().drafts.len(), 1, "signed: {signed}");
    }
}

/// An ended contact shows no limit and no number of ours.
#[test]
fn an_ended_contact_has_no_limit() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    vote_limit(&mut b, 2_000);
    renew(&mut a, 2);
    talk(&mut a, &mut b, 2);
    let shown = |d: &mut Dao| {
        let c = serde_json::to_value(contact(d)).expect("json");
        let left = ["limit", "limit_ours", "limit_theirs", "our_fingerprint", "knows_old_key"].into_iter();
        left.filter(|k| c.get(*k).is_some()).collect::<Vec<_>>()
    };
    assert_eq!(shown(&mut a), ["limit", "limit_theirs", "knows_old_key"], "control");
    end(&mut a);
    talk(&mut a, &mut b, 4);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Separated, ContactState::EndedByPartner));
    assert_eq!((shown(&mut a), shown(&mut b)), (vec![], vec![]));
}

/// A partner that answers the old key too late.
#[test]
fn an_unanswered_contact_ends_visibly() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(120);
    a.hear(&mut b);
    renew(&mut b, 2);
    assert_eq!(b.d.held(), [2; 3]);
    b.d.now += 31 * DAY;
    b.pass(120);
    assert_eq!(b.d.held(), [1; 3]);
    let draft = a.view().drafts.remove(0);
    let vote = a.propose(&draft);
    a.decide(vote);
    a.pass(120);
    b.hear(&mut a);
    assert_eq!(contact(&mut b).state, ContactState::Relink);
}

/// `b` has a new key and `a` voted on it 20 days ago; the old one is stolen.
fn after_the_grace() -> (Dao, Dao, Vec<KeyShare>) {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let old = shares_of(&b);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    verify(&mut a);
    talk(&mut a, &mut b, 6);
    for _ in 0..4 {
        a.d.now += 5 * DAY;
        b.d.now += 5 * DAY;
        a.pass(120);
        b.pass(120);
        talk(&mut a, &mut b, 2);
    }
    assert_eq!((contact(&mut a).state, b.d.held()), (ContactState::Active, vec![2; 3]));
    (a, b, old)
}

/// Whichever seat brings it.
#[test]
fn a_key_before_says_nothing_after_its_time() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b, old) = after_the_grace();
    let from = key_hex(&old);
    let (sign, key) = new_key(7);
    let told = says(&mut a, &from, Said::Rekey { gen: u32::MAX, key });
    let second = sign(&told.to_bytes());
    hand_on(&mut a, &told, forge(&old, &told), Some(second));
    for said in [Said::Separate, Said::Limit { rev: u32::MAX, bytes: 1_024, was: 1_024, saw: 0 }] {
        let s = says(&mut a, &from, said);
        hand_on(&mut a, &s, forge(&old, &s), None);
    }
    let c = contact(&mut a);
    assert_eq!((c.state, c.limit, c.limit_theirs), (ContactState::Active, Some(LIMIT_DEFAULT), None));
    renew(&mut b, 3);
    talk(&mut a, &mut b, 4);
    assert_eq!(contact(&mut a).state, ContactState::VerifyAgain, "the third key is told");
}

/// `a` votes on the new key of `b` in a pause, so it signs no confirm.
fn voted_in_a_pause() -> (Dao, Dao, Vec<KeyShare>) {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let old = shares_of(&b);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    let c = contact(&mut a);
    a.seat().cmd_diplomacy_contact_propose(&c.peer, &c.new_fingerprints[0], None, Vec::new(), None).expect("put up");
    let vote = card(&mut a, "contact");
    a.mode("paused");
    a.decide(vote);
    a.out.clear();
    (a, b, old)
}

/// Its time has not begun then, and does not go on for good.
#[test]
fn a_key_before_says_nothing_while_no_confirm_is_signed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b, old) = voted_in_a_pause();
    for _ in 0..8 {
        a.d.now += 5 * DAY;
        b.d.now += 5 * DAY;
        talk(&mut a, &mut b, 2);
    }
    for said in [Said::Separate, Said::Limit { rev: u32::MAX, bytes: 1_024, was: 1_024, saw: 0 }] {
        let s = says(&mut a, &key_hex(&old), said);
        hand_on(&mut a, &s, forge(&old, &s), None);
        let c = contact(&mut a);
        assert_ne!(c.state, ContactState::EndedByPartner);
        assert_eq!((c.limit, c.limit_theirs), (Some(LIMIT_DEFAULT), None));
    }
    a.d.now += DAY;
    b.d.now += DAY;
    a.mode("on");
    talk(&mut a, &mut b, 6);
    delivers(&mut a, &mut b, "resumed");
    delivers(&mut b, &mut a, "resumed");
}

/// What the partner itself said by it meanwhile comes in after the confirm.
#[test]
fn a_word_of_the_key_before_waits_for_the_confirm() {
    let rt = runtime();
    let _guard = rt.enter();
    for ends in [false, true] {
        let (mut a, mut b, _) = voted_in_a_pause();
        let id = say(&mut b, "under way");
        if ends {
            let to = peer(&mut b);
            b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
        }
        talk(&mut a, &mut b, 3);
        assert_ne!(contact(&mut a).state, ContactState::EndedByPartner);
        assert_eq!(rows_of(&a, 0, Folder::Inbox).len(), 0);
        a.d.now += DAY;
        b.d.now += DAY;
        a.mode("on");
        talk(&mut a, &mut b, 6);
        if ends {
            assert_eq!(contact(&mut a).state, ContactState::EndedByPartner);
        } else {
            assert_eq!(state(&b, &id), MessageState::Delivered);
            assert_eq!(rows_of(&a, 0, Folder::Inbox).len(), 1);
        }
    }
}

/// What it said in its time and we signed for stays, also for a new store.
#[test]
fn a_new_store_takes_what_a_key_before_said_in_time() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    vote_limit(&mut b, 2_000);
    talk(&mut a, &mut b, 3);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    verify(&mut a);
    talk(&mut a, &mut b, 6);
    a.d.now += 20 * DAY;
    b.d.now += 20 * DAY;
    talk(&mut a, &mut b, 2);
    std::fs::remove_dir_all(find(a.d.seats[2].1.path(), "diplomacy")).expect("lost");
    a.d.reopen();
    a.pass(600);
    for i in [0, 2] {
        let v = match a.d.seats[i].0.cmd_diplomacy_contacts().expect("view") {
            Reply::DiplomacyContacts(v) => *v,
            other => panic!("{other:?}"),
        };
        assert_eq!((v.contacts[0].state, v.contacts[0].limit_theirs), (ContactState::Active, Some(2_000)), "seat {i}");
    }
}

/// A false limit of the old key ends with the partner's next vote.
#[test]
fn a_limit_of_the_current_key_beats_an_older_one() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let old = shares_of(&b);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 2);
    verify(&mut a);
    talk(&mut a, &mut b, 6);
    let s = says(&mut a, &key_hex(&old), Said::Limit { rev: u32::MAX, bytes: 1_024, was: 1_024, saw: 0 });
    mail(&mut a, &s, forge(&old, &s), None, "");
    a.pass(60);
    assert_eq!(contact(&mut a).limit, Some(1_024), "it is heard");
    vote_limit(&mut b, 3_000_000);
    talk(&mut a, &mut b, 3);
    vote_limit(&mut a, 3_000_000);
    talk(&mut a, &mut b, 3);
    assert_eq!((contact(&mut a).limit, contact(&mut b).limit), (Some(3_000_000), Some(3_000_000)));
}

/// Whoever has the partner's key can tell of false ones beside the true one.
/// Few are kept, on every seat the same, and the vote decides.
#[test]
fn a_false_announcement_stands_beside_the_true_one() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let old = shares_of(&b);
    let from = key_hex(&old);
    let tell = |a: &mut Dao, i: u8, gen: u32, seat: usize| {
        let (sign, key) = new_key(i);
        let s = says(a, &from, Said::Rekey { gen, key });
        let second = sign(&s.to_bytes());
        a.d.seats.rotate_left(seat);
        mail(a, &s, forge(&old, &s), Some(second), "");
        a.d.seats.rotate_right(seat);
    };
    tell(&mut a, 7, u32::MAX, 0);
    a.pass(60);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 4);
    let v = a.view();
    let want = b.view().own_fingerprint.expect("key");
    let new = &v.contacts[0].new_fingerprints;
    assert!(new.len() == 2 && new.contains(&want), "{new:?}");
    let news = a.seat().partner_news();
    let of_keys = news.iter().filter(|(_, w)| matches!(w, WakeAction::Partner { news: PartnerNews::Key, .. })).count();
    assert_eq!((news.len(), of_keys), (2, 2), "each is told, and neither as a new DAO: {news:?}");

    // each seat hears them in another order
    for i in 0..30 {
        tell(&mut a, 10 + i, 3 + u32::from(i % 5), usize::from(i % 3));
        if i % 7 == 0 {
            a.d.pass(1);
        }
    }
    a.pass(180);
    let conn = conn(&mut a);
    let held = |st: &crate::State| {
        let ix = st.dip.ext.open.as_ref().expect("open").shelf.index();
        ix.rekeys_of(&conn).copied().collect::<Vec<_>>()
    };
    let first = held(&a.d.seats[0].0);
    assert_eq!(first.len(), 4);
    assert!(a.d.seats.iter().all(|(st, _)| held(st) == first));

    let c = contact(&mut a);
    assert!(c.new_fingerprints.contains(&want));
    a.seat().cmd_diplomacy_contact_propose(&c.peer, &want, None, Vec::new(), None).expect("put up");
    let vote = card(&mut a, "contact");
    a.decide(vote);
    talk(&mut a, &mut b, 6);
    let c = contact(&mut a);
    assert_eq!((c.state, c.fingerprint), (ContactState::Active, want));
    assert_eq!(held(&a.d.seats[2].0).len(), 1, "the way to it is left");
    delivers(&mut a, &mut b, "after");
}

/// With four false ones told first the true key is not shown: the way on is an
/// end and a new link.
#[test]
fn false_announcements_do_not_stop_a_new_connection() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let old = shares_of(&b);
    for i in 0..4 {
        let (sign, key) = new_key(10 + i);
        let s = says(&mut a, &key_hex(&old), Said::Rekey { gen: 1, key });
        let second = sign(&s.to_bytes());
        mail(&mut a, &s, forge(&old, &s), Some(second), "");
    }
    a.pass(60);
    renew(&mut b, 2);
    talk(&mut a, &mut b, 4);
    let want = b.view().own_fingerprint.expect("key");
    let c = contact(&mut a);
    assert!(c.new_fingerprints.len() == 4 && !c.new_fingerprints.contains(&want));

    let to = peer(&mut a);
    a.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    talk(&mut a, &mut b, 3);
    assert_eq!(contact(&mut b).state, ContactState::EndedByPartner);
    let to = peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    talk(&mut a, &mut b, 3);

    let draft = a.import(&b.link());
    assert_eq!(draft.fingerprint, want);
    let vote = a.propose(&draft);
    a.decide(vote);
    talk(&mut a, &mut b, 2);
    let draft = b.view().drafts.remove(0);
    let vote = b.propose(&draft);
    b.decide(vote);
    talk(&mut a, &mut b, 3);
    delivers(&mut a, &mut b, "anew");
    delivers(&mut b, &mut a, "anew");
    let v = a.view();
    let live: Vec<_> = v.contacts.iter().filter(|c| c.state == ContactState::Active).collect();
    assert!(live.len() == 1 && live[0].fingerprint == want && live[0].new_fingerprints.is_empty(), "{live:?}");
}

/// Whoever has the partner's key.
#[test]
fn a_past_nobody_shares_lifts_no_limit() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    for bytes in [3_000, 2_000] {
        vote_limit(&mut b, bytes);
        vote_limit(&mut a, bytes);
        talk(&mut a, &mut b, 3);
    }
    assert_eq!(contact(&mut a).limit, Some(2_000));
    let theirs = shares_of(&b);
    let s = says(&mut a, &key_hex(&theirs), Said::Limit { rev: 9, bytes: 7_777, was: LIMIT_DEFAULT, saw: 9 });
    mail(&mut a, &s, forge(&theirs, &s), None, "");
    a.pass(60);
    let c = contact(&mut a);
    assert_eq!((c.limit, c.limit_theirs), (Some(2_000), Some(7_777)));
}

/// A partner that keeps to no agreement.
#[test]
fn a_partner_alone_lifts_no_limit() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let theirs = shares_of(&b);
    let from = key_hex(&theirs);
    let s = says(&mut a, &from, Said::Limit { rev: 1, bytes: 1_025, was: 50_000_000, saw: 0 });
    mail(&mut a, &s, forge(&theirs, &s), None, "");
    a.pass(60);
    assert_eq!(contact(&mut a).limit, Some(1_025), "it may take less");

    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let theirs = shares_of(&b);
    let from = key_hex(&theirs);
    vote_limit(&mut b, 3_000);
    vote_limit(&mut b, 2_000);
    vote_limit(&mut a, 2_000);
    talk(&mut a, &mut b, 3);
    assert_eq!(contact(&mut a).limit, Some(2_000));
    let send = |a: &mut Dao, id: &str, len: usize| {
        let text = "x".repeat(len);
        let content = content_digest(Some(&ExtText(text.clone())), None, &[]);
        let s = says(a, &from, Said::Message { id: id.repeat(32), reply_to: None, content });
        mail(a, &s, forge(&theirs, &s), None, &text);
        a.pass(60);
        rows_of(a, 0, Folder::Inbox).len()
    };
    assert_eq!(send(&mut a, "ab", 60_000), 1, "decided before, perhaps");
    a.d.now += 15 * DAY;
    a.pass(60);
    // another vote of the partner's starts no new time
    let s = says(&mut a, &from, Said::Limit { rev: 9, bytes: 50_000_000, was: 2_000, saw: 1 });
    mail(&mut a, &s, forge(&theirs, &s), None, "");
    a.pass(60);
    let held = rows_of(&a, 0, Folder::Inbox).len();
    assert_eq!(send(&mut a, "cd", 2_001), held);
    assert_eq!(send(&mut a, "ef", 2_000), held + 1);
}

/// Our limit was signed by a key the partner no longer hears.
#[test]
fn a_limit_is_said_again_by_the_new_key() {
    limit_over_a_pause(5);
}

/// The same while it still hears it.
#[test]
fn a_limit_outlives_a_short_pause() {
    limit_over_a_pause(1);
}

fn limit_over_a_pause(steps: usize) {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut a, 2);
    talk(&mut a, &mut b, 2);
    vote_limit(&mut a, 2_000);
    a.pass(70);
    let sent = a.out.iter().flat_map(said).filter(|s| matches!(s.said(), Said::Limit { .. })).count();
    a.out.clear();
    a.mode("paused");
    verify(&mut b);
    b.pass(120);
    a.hear(&mut b);
    a.out.clear();
    for _ in 0..steps {
        a.d.now += 5 * DAY;
        b.d.now += 5 * DAY;
        a.pass(120);
        b.pass(120);
        a.out.clear();
        a.hear(&mut b);
    }
    a.mode("on");
    let mut again = 0;
    for _ in 0..3 {
        a.pass_by(8 * 3_600, 30, 1);
        again += a.out.iter().flat_map(said).filter(|s| matches!(s.said(), Said::Limit { .. })).count();
        b.pass(120);
        talk(&mut a, &mut b, 2);
    }
    assert!(sent > 0 && again > 0);
    vote_limit(&mut b, 2_000);
    talk(&mut a, &mut b, 4);
    let limits = (a.view().contacts[0].limit, b.view().contacts[0].limit);
    assert_eq!(limits, (Some(2_000), Some(2_000)));
}

/// While it is not agreed.
#[test]
fn a_limit_can_be_voted_on_again() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let to = peer(&mut a);
    assert!(a.seat().cmd_diplomacy_limit(to.clone(), LIMIT_DEFAULT).is_err());
    vote_limit(&mut a, 2_000);
    vote_limit(&mut a, 2_000);
    talk(&mut a, &mut b, 2);
    vote_limit(&mut b, 2_000);
    talk(&mut a, &mut b, 2);
    assert_eq!((contact(&mut a).limit, contact(&mut b).limit), (Some(2_000), Some(2_000)));
    assert!(a.seat().cmd_diplomacy_limit(to, 2_000).is_err());
}

/// What the first key said and heard comes back, though the chain names it no
/// more, and nobody is asked to sign it again.
#[test]
fn a_new_store_takes_what_a_key_no_longer_named_said() {
    new_store_after(&[2, 3]);
}

/// The same while the chain still names it, and with one more between.
#[test]
fn a_new_store_after_other_numbers_of_new_keys() {
    new_store_after(&[2]);
    new_store_after(&[2, 3, 4]);
}

fn new_store_after(gens: &[u32]) {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let (x, _) = (say(&mut a, "from a"), say(&mut b, "from b"));
    talk(&mut a, &mut b, 4);
    assert_eq!(state(&a, &x), MessageState::Delivered);
    for gen in gens.iter().copied() {
        renew(&mut a, gen);
        talk(&mut a, &mut b, 2);
        verify(&mut b);
        talk(&mut a, &mut b, 6);
    }
    assert_eq!((a.state(), b.state()), (ContactState::Active, ContactState::Active));
    assert_eq!((state(&a, &x), rows_of(&a, 2, Folder::Inbox).len()), (MessageState::Delivered, 1));
    std::fs::remove_dir_all(find(a.d.seats[2].1.path(), "diplomacy")).expect("lost");
    a.d.reopen();
    a.pass(600);
    let of = |i: usize| {
        let out = rows_of(&a, i, Folder::Outbox).iter().find(|r| r.id == x).map(|r| r.state);
        (out, rows_of(&a, i, Folder::Inbox).len())
    };
    let now = a.d.now;
    let wants = a.d.seats[2].0.dip_wants(now).len();
    assert_eq!((of(2), wants), (of(0), 0));
}

/// The members choose branches without the block that dropped the shares of a
/// key: nothing can tell the partner that knows it of another.
#[test]
fn a_branch_choice_that_cuts_a_partner_off_shows_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let first = a.d.b.clone();
    renew(&mut a, 2);
    talk(&mut a, &mut b, 2);
    let state = |a: &Dao, i: usize| match a.d.seats[i].0.cmd_diplomacy_contacts().expect("view") {
        Reply::DiplomacyContacts(v) => (v.contacts[0].state, v.contacts[0].knows_old_key),
        other => panic!("{other:?}"),
    };
    // a store lost on one seat alone says nothing of the others
    std::fs::write(store_dir(a.d.seats[2].1.path()).join("shares.state"), b"junk").expect("damage");
    a.d.reopen();
    a.pass(120);
    assert_eq!([state(&a, 0), state(&a, 2)], [(ContactState::Active, true); 2]);

    let vote = put_up(&mut a, "held", None);
    a.mode("paused");
    a.decide(vote.clone());
    let held = vote["id"].as_str().expect("id");
    let waits = |a: &Dao| {
        let row = rows_of(a, 0, Folder::Outbox).into_iter().find(|r| r.id == held).expect("decided");
        (row.state, row.waits.iter().map(|w| w.why).collect::<Vec<_>>())
    };
    assert_eq!(waits(&a), (MessageState::Held, vec![]));
    let second = a.d.b.clone();
    a.decide(json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    a.pass(120);
    assert_eq!(a.d.slots(), [vec![(2, true)], vec![(2, true)], vec![]]);
    choose(&mut a, second);
    a.pass(120);
    assert_eq!([state(&a, 0), state(&a, 2)], [(ContactState::Relink, true), (ContactState::Active, true)]);
    assert_eq!(waits(&a), (MessageState::Held, vec![WaitReason::Relink]));
    a.mode("on");
    a.pass(60);
    assert_relinks(&mut a);
    assert_eq!(waits(&a), (MessageState::Signing, vec![WaitReason::Relink]));

    choose(&mut a, first);
    a.pass(120);
    for (st, _) in &mut a.d.seats {
        st.cmd_diplomacy_key_restart(true).expect("displaced");
    }
    a.pass(120);
    assert_eq!(state(&a, 0), (ContactState::Relink, false), "the key it knows is the current one");
    assert_relinks(&mut a);
}

/// The state and the refusals say the same, and no number of a key that is over
/// is read out.
fn assert_relinks(d: &mut Dao) {
    let c = contact(d);
    assert_eq!((c.state, c.our_fingerprint), (ContactState::Relink, None));
    let text = Some(ExtText("Hello".into()));
    assert_eq!(refusal(d.seat().cmd_diplomacy_message(c.peer.clone(), text, None, None)), DiplomacyRefusal::Relink);
    assert_eq!(refusal(d.seat().cmd_diplomacy_limit(c.peer, 2_000)), DiplomacyRefusal::Relink);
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
    let c = contact(&mut b);
    assert_eq!(c.state, ContactState::Relink);
    b.out.clear();
    b.pass(900);
    let from: Vec<_> = b.out.iter().flat_map(said).map(|s| s.said().tag()).collect();
    assert!(from.is_empty(), "{from:?}");
    // nothing would ever sign it
    let r = b.seat().cmd_diplomacy_message(c.peer.clone(), Some(ExtText("Hello".into())), None, None);
    assert_eq!(refusal(r), DiplomacyRefusal::Relink);
    assert!(b.seat().proposals.values().all(|p| p.payload["op"] != "message"));
    assert_eq!(refusal(b.seat().cmd_diplomacy_limit(c.peer.clone(), LIMIT_DEFAULT * 2)), DiplomacyRefusal::Relink);
    assert!(b.seat().proposals.values().all(|p| p.payload["op"] != "limit"));

    // the way out: end it, then a new link
    b.decide(json!({ "op": "separate", "peer": c.peer, "history": "keep" }));
    b.pass(300);
    let draft = a.import(&b.link());
    let vote = a.propose(&draft);
    a.decide(vote);
    a.pass(120);
    b.hear(&mut a);
    let draft = b.view().drafts.remove(0);
    let vote = b.propose(&draft);
    b.decide(vote);
    talk(&mut a, &mut b, 3);
    let live = |d: &mut Dao| d.view().contacts.iter().filter(|c| c.state == ContactState::Active).count();
    assert_eq!(live(&mut b), 1);
    let to = b.view().contacts.into_iter().find(|c| c.state == ContactState::Active).expect("anew").peer;
    b.seat().cmd_diplomacy_message(to, Some(ExtText("Hello again".into())), None, None).expect("put up");
}

/// The partner writes to the first key while the third has pushed that out in a
/// block that is not final: the receipt waits for what becomes of the block.
#[test]
fn a_receipt_waits_for_a_key_that_may_come_back() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut a, 2);
    let late = say(&mut b, "late");
    let record = next_key(&mut a, 3);
    let before = a.d.b.clone();
    a.apply(record);
    a.pass(60);
    talk(&mut a, &mut b, 3);
    assert_ne!(state(&b, &late), MessageState::Delivered, "nothing signs with that key now");

    let owed = |a: &Dao| -> Vec<usize> { a.d.seats.iter().map(|(st, _)| st.dip.ext.open.as_ref().expect("open").shelf.index().owed.len()).collect() };
    a.d.now += (a.seat().compaction_windows().0 + 1) * DAY;
    a.pass(120);
    assert_eq!(owed(&a), [1; 3], "it outlives the history");
    assert_ne!(contact(&mut a).state, ContactState::Relink);
    let root = *a.seat().dip.ext.open.as_ref().expect("open").shelf.index().owed.first().expect("owed");
    let (_, c) = a.seat().dip_contacts()[0].clone();
    let ended = Ended { id: 1, history: History::Keep, contact: c };
    let now = a.d.now;
    let st = a.seat();
    assert!(st.dip_remembered(st.dip.ext.open.as_ref().expect("open"), Party::Ended(&ended), now));

    a.d.b = before;
    let chosen = a.d.b.blocks.clone();
    a.d.all(|st| st.adopt_chain(chosen.clone()));
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "", "logo": false }));
    a.pass(300);
    assert_eq!(owed(&a), [0; 3], "signed after all");
    let o = a.d.seats[0].0.dip.ext.open.as_ref().expect("open");
    let end = &o.shelf.tomb(&root).expect("its time was over");
    assert_eq!(end.retry, late);
    assert!(matches!(end.kind, End::Heard { receipt: Some(_), .. }), "{:?}", end.kind);
}

/// A partner that votes on our second key when we already have a third.
#[test]
fn a_late_vote_on_a_key_leads_to_the_next() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    renew(&mut a, 2);
    talk(&mut a, &mut b, 2);
    renew(&mut a, 3);
    assert_eq!(a.d.held(), [2; 3]);
    verify(&mut b);
    talk(&mut a, &mut b, 4);
    verify(&mut b);
    talk(&mut a, &mut b, 6);
    assert_eq!((contact(&mut a).state, contact(&mut b).state), (ContactState::Active, ContactState::Active));
    reads_out(&mut a, &mut b);
    delivers(&mut a, &mut b, "after");
    delivers(&mut b, &mut a, "after");
}

fn four() -> Dao {
    Dao::of(super::drive_tests::Desk::of(&["a", "b", "c", "d"], 2, &[molt_core::diplomacy::DIPLOMACY_FEATURE]), "Ada")
}

/// A seat makes a link with the old key and is gone: enough others compare, and
/// none of them can know of it.
#[test]
fn a_share_waits_for_links_nobody_heard_of() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = four();
    let record = next_key(&mut a, 2);
    a.d.seats[3].0.cmd_diplomacy_link_create().expect("a link");
    a.d.away = vec![3];
    a.decide(record);
    a.pass(2_000);
    assert_eq!(a.d.held()[..3], [2; 3]);
    a.d.now += 20 * DAY;
    a.pass(2_000);
    assert_eq!(a.d.held()[..3], [2; 3]);
    a.d.away.clear();
    a.pass(2_000);
    assert_eq!((a.view().links, a.d.held()), (1, vec![2; 4]), "the seat is back in time");
    a.d.now += 11 * DAY;
    a.pass(2_000);
    assert_eq!((a.view().links, a.d.held()), (0, vec![1; 4]), "no link works any more");
}

/// Neither the chain nor a branch choice waits for a link.
#[test]
fn a_share_the_chain_takes_goes_at_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let first = a.d.b.clone();
    renew(&mut a, 2);
    a.pass(2_000);
    assert_eq!(a.d.held(), [2; 3]);
    let second = a.d.b.clone();
    a.decide(json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    a.pass(60);
    assert_eq!(a.d.slots(), vec![vec![(2, true)]; 3]);

    choose(&mut a, second);
    a.pass(60);
    choose(&mut a, first);
    a.pass(60);
    assert!(a.d.held().iter().all(|n| *n == 0), "{:?}", a.d.held());
}

/// In a pause the new key gets no card. The last one of the old key ends.
#[test]
fn a_share_goes_in_a_pause_too() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.mode("paused");
    renew(&mut a, 2);
    a.pass(2_000);
    assert_eq!(a.d.held(), [2; 3]);
    a.d.now += 60 * DAY;
    a.pass(2_000);
    assert_eq!(a.d.held(), [1; 3]);
}

/// Every card of the old key is lost, and with them when the last one ends: a
/// share waits as long as any could last, from what its seat knows by itself.
#[test]
fn a_share_waits_for_cards_nobody_holds_any_more() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.mode("paused");
    let lose = |a: &mut Dao| {
        a.d.all(|st| {
            st.dip.ext.open = None;
            st.active.as_ref().expect("active").handle.reset_ext_blocking(molt_core::ext_store::Book::Diplomacy).expect("reset");
        });
    };
    lose(&mut a);
    renew(&mut a, 2);
    a.pass(2_000);
    assert_eq!(a.d.held(), [2; 3], "nobody knows of a card");
    a.d.now += 40 * DAY;
    a.d.reopen();
    a.pass(2_000);
    assert_eq!(a.d.held(), [2; 3]);
    // the time is lost as well: it starts again
    lose(&mut a);
    a.pass(2_000);
    a.d.now += 50 * DAY;
    a.pass(2_000);
    assert_eq!(a.d.held(), [2; 3]);
    a.d.reopen();
    a.d.now += 2 * DAY;
    a.pass(2_000);
    assert_eq!(a.d.held(), [1; 3], "over a restart too");
}
