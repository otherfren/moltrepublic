// SPDX-License-Identifier: GPL-3.0-or-later

//! What one partner, or fewer than m seats, cannot do to the others.

use molt_core::diplomacy::{connection, Card, DiplomacyRefusal, Folder, MessageState, MessageView, Said, Statement, CONTACTS_MAX, MESSAGES_KEPT, SEPARATED_KEPT};
use molt_core::ext_store::{content_digest, Arrival, Book, DipContent, DipMark, DipRecord, DipStatement, ExtText, Inbound, InboxKey, Invite, MemberSecret, Receipt, Sent, Side};
use molt_core::consulate::ModeValue;
use molt_core::vault::SecretBytes;
use molt_core::Reply;
use molt_daokey::seal;
use molt_net::ext_frames::record_frames;
use molt_storage::ext_files::INDEX_CAP;
use molt_storage::{identity_sign, SigningKey};
use serde_json::{json, Value};

use super::contact_tests::{refusal, said, Dao};
use super::drive_tests::runtime;
use super::Diplomacy;
use crate::ext_store::shelf::{hash_of, len64, Stood, StoreRecord, Tomb, INDEX_MAX, TOMBS_MAX};
use crate::wallet_run::tests::finalize;
use crate::State;

pub(super) const RELAY: &str = "ws://relay.example";
pub(super) const DAY: u64 = 86_400;

/// A partner whose DAO key one test holds whole.
pub(super) struct Ghost {
    pub(super) sk: SigningKey,
    pub(super) pk: String,
    pub(super) nonce: String,
    pub(super) ours: String,
    pub(super) peer: String,
    pub(super) key: String,
}

impl Ghost {
    pub(super) fn new(a: &mut Dao, n: u8, name: &str) -> Self {
        let sk = SigningKey::from_bytes(&[n; 32]);
        let pk = hex::encode(sk.verifying_key().to_bytes());
        let key = a.view().key.expect("a key");
        let g = Self { sk, pk, nonce: format!("{n:02x}").repeat(32), ours: format!("{:02x}", n + 100).repeat(32), peer: format!("{n:02x}").repeat(8), key };
        a.decide(json!({ "op": "contact", "peer": g.peer, "rev": 1, "pk": g.pk, "name": name, "nonce": g.ours, "relays": [RELAY] }));
        let card = g.card(1, name, a.d.now + 300 * DAY);
        let confirm = g.confirm(1, &card);
        for i in 0..3 {
            g.mail(&mut a.d.seats[i].0, &card, None);
            g.mail(&mut a.d.seats[i].0, &confirm, None);
        }
        a.pass(300);
        a.out.clear();
        g
    }

    pub(super) fn card(&self, rev: u32, name: &str, not_after: u64) -> Statement {
        let card = Card {
            rev, name: name.into(), desc: String::new(), logo: None, inbox_epoch: 1, inbox_pk: "04".repeat(32),
            inbox_not_after: not_after, relays: vec![RELAY.into()],
        };
        Statement::new(&self.pk, None, None, Said::Card(card)).expect("card")
    }

    pub(super) fn confirm(&self, rev: u32, card: &Statement) -> Statement {
        let conn = connection(&self.nonce, &self.ours);
        let said = Said::Confirm { rev, nonce: self.nonce.clone(), peer_nonce: Some(self.ours.clone()), card: card.digest() };
        Statement::new(&self.pk, Some(&self.key), Some(&conn), said).expect("confirm")
    }

    pub(super) fn message(&self, id: &str, text: &str) -> Statement {
        let conn = connection(&self.nonce, &self.ours);
        let content = content_digest(Some(&ExtText(text.into())), None, &[]);
        Statement::new(&self.pk, Some(&self.key), Some(&conn), Said::Message { id: id.into(), reply_to: None, content }).expect("message")
    }

    pub(super) fn separate(&self) -> Statement {
        let conn = connection(&self.nonce, &self.ours);
        Statement::new(&self.pk, Some(&self.key), Some(&conn), Said::Separate).expect("notice")
    }

    /// What a listener of ours takes from the relay.
    pub(super) fn mail(&self, st: &mut State, s: &Statement, text: Option<&str>) {
        let mut signature = [0; 64];
        hex::decode_to_slice(identity_sign(&self.sk, &s.to_bytes()), &mut signature).expect("hex");
        let text = text.unwrap_or_default().as_bytes().to_vec();
        let e = seal::Envelope { statement: s.to_bytes(), signature, text, json: Vec::new(), second: None };
        st.cmd_net_dip_mail(&self.peer, &SecretBytes(e.encode().expect("fits").to_vec()), None).expect("ack");
    }
}

/// A record as the hostile seat `from` puts it on the group's channel.
pub(super) fn hand(st: &mut State, from: &str, rec: &DipRecord) {
    let hash = st.dip.ext.open.as_ref().expect("open").shelf.name(rec);
    for f in record_frames(Book::Diplomacy, hash, &rec.to_bytes()).expect("frames") {
        st.cmd_net_ext_frame(from, &f).expect("ack");
    }
}

pub(super) fn holds(st: &State, s: &Statement) -> bool {
    st.dip.ext.open.as_ref().expect("open").shelf.index().inbound(&hash_of(&s.digest())).is_some()
}

pub(super) fn rows(st: &State, folder: Folder) -> Vec<MessageView> {
    match st.cmd_diplomacy_list(&super::message_tests::listing(folder)).expect("a page") {
        Reply::DiplomacyList(v) => v.rows,
        other => panic!("{other:?}"),
    }
}

pub(super) fn kind(p: &super::post::Parcel) -> &'static str {
    said(p).last().expect("said").said().tag()
}

pub(super) fn count(d: &Dao, peer: &str, what: &str) -> usize {
    d.out.iter().filter(|p| p.peer == peer && kind(p) == what).count()
}

pub(super) fn put_up(a: &mut Dao, to: &str, text: &str) -> Value {
    a.seat().cmd_diplomacy_message(to.into(), Some(ExtText(text.into())), None, None).expect("put up");
    let cards = a.seat().proposals.iter().filter(|(_, p)| p.payload["op"] == "message");
    let card = cards.max_by_key(|(id, _)| **id).expect("a card").1.payload.clone();
    a.pass(10);
    card
}

pub(super) const RECEIPT: &str = "molt-dip-receipt-v1";
pub(super) const MESSAGE: &str = "molt-dip-message-v1";

/// What `from` has of this message, as `to` gets it from there.
pub(super) fn pass_on(a: &mut Dao, from: usize, to: usize, s: &Statement) {
    let st = &a.d.seats[from].0;
    let o = st.dip.ext.open.as_ref().expect("open");
    let all: Vec<Vec<u8>> = o.shelf.root(&hash_of(&s.digest())).expect("held").records().filter_map(|h| st.ext_bytes(o, &h.hash)).collect();
    let name = a.d.seats[from].0.member();
    for bytes in all {
        hand(&mut a.d.seats[to].0, &name, &DipRecord::from_bytes(&bytes).expect("a record"));
    }
}

/// A partner alone, without a hostile seat of ours: its two texts split four
/// seats in halves, and three have to sign.
#[test]
fn a_partner_alone_blocks_no_receipt_in_three_of_four() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::of(super::drive_tests::Desk::of(&["a", "b", "c", "d"], 3, &[molt_core::diplomacy::DIPLOMACY_FEATURE]), "Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let first = p.message(&"aa".repeat(32), "first");
    p.mail(a.seat(), &first, Some("first"));
    a.pass(900);
    assert!(count(&a, &p.peer, RECEIPT) > 0, "control: a receipt with three of four");
    a.out.clear();
    let id = "bb".repeat(32);
    let two = [p.message(&id, "one"), p.message(&id, "two")];
    for (i, s) in two.iter().enumerate() {
        p.mail(&mut a.d.seats[i].0, s, Some(["one", "two"][i]));
        pass_on(&mut a, i, i + 2, s);
    }
    a.pass_by(6 * 3_600, 20, 2);
    let texts: Vec<_> = (0..4).map(|s| rows(&a.d.seats[s].0, Folder::Inbox)[0].external.as_ref().and_then(|e| e.text.clone()).map(|t| t.0)).collect();
    assert!(count(&a, &p.peer, RECEIPT) > 0, "never acknowledged");
    assert!(texts.iter().all(|t| *t == texts[0]), "{texts:?}");
}

/// No m seats could sign its receipt in all that time. It goes, no seat hands
/// it back to another, and the partner may say it again.
#[test]
fn a_message_never_acknowledged_goes_and_may_come_again() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let head = a.d.b.blocks.last().expect("tip").height;
    let others = |st: &State| super::drive_tests::ABC.into_iter().filter(|s| *s != st.member()).map(|s| (s.to_string(), head + 1)).collect();
    a.d.all(|st| st.chain.peer_heights = others(st));
    let m = p.message(&"aa".repeat(32), "hello");
    p.mail(a.seat(), &m, Some("hello"));
    a.pass(120);
    assert!(a.d.seats.iter().all(|(st, _)| holds(st, &m)), "control");
    a.pass_by(8 * DAY, 600, 1);
    assert!(!a.d.seats.iter().any(|(st, _)| holds(st, &m)), "it stays");
    a.d.all(|st| st.chain.peer_heights.clear());
    p.mail(a.seat(), &m, Some("hello"));
    a.pass(900);
    assert!(a.d.seats.iter().all(|(st, _)| holds(st, &m)), "said again, and refused");
    assert!(count(&a, &p.peer, RECEIPT) > 0);
}

/// Twenty partners, one of them with far too much: each comes up.
#[test]
fn partners_take_turns() {
    let all = || (0..100).map(|n| (0, n)).chain((1..20).map(|p| (p, 1_000 * p))).map(|(p, n)| (p.to_string(), n.to_string(), n));
    let of = |turn| super::contact::in_turns(all(), turn, |n| (n != 1_000).then_some(n));
    let mut seen = std::collections::BTreeSet::new();
    for turn in 0..100 {
        let now = of(turn);
        assert_eq!(now.len(), 12);
        assert!(now.iter().filter(|n| **n < 100).count() <= 1, "{now:?}");
        seen.extend(now);
    }
    assert_eq!(seen.iter().filter(|n| **n >= 1_000).count(), 18, "all but the one that is not due");
    let few = super::contact::in_turns(all().filter(|(.., n)| *n < 3_000), 0, Some);
    assert_eq!(few.iter().filter(|n| **n < 100).count(), 10, "free places are used");
}

/// The signatures under way are those of the first places.
#[test]
fn a_statement_that_is_done_leaves_the_others_their_places() {
    for partners in [1, 3, 40] {
        for turn in 0..200 {
            let of = |gone: Option<u64>| {
                let all = (0..40_u64).filter(|n| Some(*n) != gone).map(|n| ((n % partners).to_string(), n.to_string(), n));
                super::contact::in_turns(all, turn, Some)
            };
            let before = of(None);
            for done in &before {
                let after = of(Some(*done));
                assert!(before.iter().filter(|n| *n != done).all(|n| after.contains(n)), "{partners} partners, turn {turn}");
            }
        }
    }
}

/// One partner says different things under one id to different
/// seats; the others' receipts must still go out.
#[test]
fn a_partner_with_two_texts_blocks_no_other_partners_receipts() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let (p, q) = (Ghost::new(&mut a, 1, "P"), Ghost::new(&mut a, 2, "Q"));
    let first = q.message(&"aa".repeat(32), "first");
    q.mail(a.seat(), &first, Some("first"));
    a.pass(600);
    assert!(count(&a, &q.peer, RECEIPT) > 0, "control: a receipt within ten minutes");

    for i in 0..13_u64 {
        let id = format!("{i:064x}");
        for seat in 0..3 {
            let low = |n: &u32| p.message(&id, &format!("{seat}/{n}")).digest().starts_with("00");
            let text = format!("{seat}/{}", (0..).find(low).expect("some"));
            p.mail(&mut a.d.seats[seat].0, &p.message(&id, &text), Some(&text));
        }
    }
    a.out.clear();
    let next = q.message(&"bb".repeat(32), "next");
    assert!(!next.digest().starts_with("00"));
    q.mail(a.seat(), &next, Some("next"));
    a.pass_by(6 * 3_600, 20, 2);
    assert!((0..3).all(|s| holds(&a.d.seats[s].0, &next)), "all seats have it");
    assert!(count(&a, &q.peer, RECEIPT) > 0, "Q is not acknowledged");
    let texts = |i: usize| {
        let of = rows(&a.d.seats[i].0, Folder::Inbox).into_iter().filter(|r| r.peer == p.peer);
        let mut t: Vec<String> = of.filter_map(|r| Some(r.external?.text?.0)).collect();
        t.sort();
        t
    };
    assert_eq!(texts(0).len(), 13, "one text under each id");
    assert_eq!((texts(0), texts(0)), (texts(1), texts(2)));
    assert!(count(&a, &p.peer, RECEIPT) >= 13, "P gets its own as well");
    // what does not count is gone everywhere
    let held = |st: &State| st.dip.ext.open.as_ref().expect("open").shelf.index().messages_of(&connection(&p.nonce, &p.ours)).count();
    assert_eq!(a.d.seats.iter().map(|(st, _)| held(st)).collect::<Vec<_>>(), [13; 3]);
}

/// Up to m-1 seats are hostile: one writes two texts under one id.
#[test]
fn a_seat_shows_the_text_that_was_decided() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let (rid, now) = (a.seat().republic_id(), a.d.now);
    let write = |text: &str| {
        let mut c = DipContent {
            id: "ee".repeat(32), peer: p.peer.clone(), reply_to: None, salt: "11".repeat(32), text: Some(ExtText(text.into())), json: None,
            files: Vec::new(), by: "c".into(), at: now, sig: String::new(),
        };
        c.sig = identity_sign(a.d.b.key("c"), &c.signed_bytes(&rid));
        c
    };
    let (shown, decided) = (write("We decline."), write("We accept."));
    hand(&mut a.d.seats[0].0, "c", &DipRecord::Content(shown));
    for i in [1, 2] {
        let from = if i == 2 { "b" } else { "c" };
        hand(&mut a.d.seats[i].0, from, &DipRecord::Content(decided.clone()));
    }
    a.decide(json!({ "op": "message", "id": decided.id, "peer": p.peer, "reply_to": null, "version": decided.derived_version(&rid), "epoch": 0 }));
    a.pass_by(2 * 3_600, 20, 2);
    let of = |s: usize| rows(&a.d.seats[s].0, Folder::Outbox).into_iter().map(|r| (r.state, r.text.map(|t| t.0))).collect::<Vec<_>>();
    assert!(of(0).iter().all(|(_, t)| t.as_deref() != Some("We decline.")), "a text nobody decided, as the DAO's message");
}

/// The vote card shows what is voted on, or nothing.
#[test]
fn a_vote_shows_the_text_it_is_about() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let (rid, now) = (a.seat().republic_id(), a.d.now);
    let [other, meant] = ["We decline.", "We accept."].map(|text| {
        let mut c = DipContent {
            id: "ee".repeat(32), peer: p.peer.clone(), reply_to: None, salt: "11".repeat(32), text: Some(ExtText(text.into())), json: None,
            files: Vec::new(), by: "c".into(), at: now, sig: String::new(),
        };
        c.sig = identity_sign(a.d.b.key("c"), &c.signed_bytes(&rid));
        c
    });
    hand(a.seat(), "c", &DipRecord::Content(other));
    let vote = json!({ "op": "message", "id": meant.id, "peer": p.peer, "reply_to": null, "version": meant.derived_version(&rid), "epoch": 0 });
    a.seat().propose_payload(molt_core::Surface::Diplomacy, vote).expect("put up");
    let shown = |a: &mut Dao| {
        let read = match a.seat().cmd_diplomacy_read(&"ee".repeat(32)) {
            Ok(Reply::DiplomacyMessage(m)) => m.text.map(|t| t.0),
            _ => None,
        };
        rows(a.seat(), Folder::Outbox).into_iter().filter_map(|r| Some(r.text?.0)).chain(read).collect::<Vec<_>>()
    };
    assert_eq!(shown(&mut a), Vec::<String>::new(), "another text on the card");
    a.pass(60);
    hand(a.seat(), "b", &DipRecord::Content(meant));
    a.pass(60);
    assert_eq!(shown(&mut a), ["We accept."], "on the card, in no list");
}

/// Two cards of one number.
#[test]
fn two_cards_of_one_number_end_as_one() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    for (seat, name) in [(0, "Good"), (1, "Bad")] {
        let c = p.card(2, name, a.d.now + 300 * DAY);
        p.mail(&mut a.d.seats[seat].0, &c, None);
    }
    a.pass_by(3 * DAY, 60, 1);
    let of = |st: &State| match st.cmd_diplomacy_contacts().expect("view") {
        Reply::DiplomacyContacts(v) => v.contacts[0].external.as_ref().map(|e| e.name.clone()),
        other => panic!("{other:?}"),
    };
    let names: Vec<_> = a.d.seats.iter().map(|(st, _)| of(st)).collect();
    assert!(names.iter().all(|n| *n == names[0]), "{names:?}");
}

/// A hostile seat of ours with a partner: the partner's share of a day.
#[test]
fn a_false_arrival_time_lifts_no_daily_share() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let rid = a.seat().republic_id();
    let mut stored = Vec::new();
    for (first, lie) in [(0_u64, false), (1_000, true)] {
        a.pass(DAY + 60);
        let mut held = 0;
        for i in 0..200_u64 {
            let s = p.message(&format!("{:064x}", i + first), "x");
            p.mail(a.seat(), &s, Some("x"));
            if lie {
                let mut arr = Arrival { digest: s.digest(), via: "c".into(), at: 1, invite: None, sig: String::new() };
                arr.sig = identity_sign(a.d.b.key("c"), &arr.signed_bytes(&rid));
                hand(a.seat(), "c", &DipRecord::Arrival(arr));
                a.d.now += 1;
                let now = a.d.now;
                a.seat().presence.clock_override = Some(now);
            }
            held += usize::from(holds(a.seat(), &s));
        }
        stored.push(held);
    }
    assert_eq!(stored, [60, 60], "of 200, without and with the false times");
}

/// A seat that catches up takes a partner's mail all the same.
#[test]
fn what_others_hand_over_takes_no_daily_share() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let mails: Vec<Statement> = (0..61_u64).map(|i| p.message(&format!("{i:064x}"), "x")).collect();
    for (i, s) in mails.iter().take(60).enumerate() {
        p.mail(&mut a.d.seats[1].0, s, Some("x"));
        if i % 20 == 19 {
            a.pass(60);
        }
    }
    a.pass(300);
    assert!(mails.iter().take(60).all(|s| holds(&a.d.seats[0].0, s)), "handed over");
    p.mail(a.seat(), &mails[60], Some("x"));
    assert!(holds(a.seat(), &mails[60]));
}

/// The vote that ends a pause is not final.
#[test]
fn the_end_of_a_pause_waits_like_any_decision() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    a.mode("paused");
    a.decide(card);
    a.pass(900);
    assert_eq!(count(&a, &p.peer, MESSAGE), 0, "held");
    let rev = a.seat().diplomacy_mode().rev + 1;
    a.apply(json!({ "op": "mode", "rev": rev, "value": "on", "off_rev": 0 }));
    a.pass(300);
    assert_eq!(count(&a, &p.peer, MESSAGE), 0, "sent on a vote that is neither final nor ten minutes old");
}

/// A seat that was away does not know of the cancel yet.
#[test]
fn a_seat_that_is_behind_sends_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    let id = card["id"].as_str().expect("id").to_string();
    a.decide(card);
    a.pass(300);
    assert!(count(&a, &p.peer, MESSAGE) > 0, "control");
    a.out.clear();
    let next = a.next();
    let change = molt_core::ChainChange::Applied { proposal_id: next, surface: molt_core::Surface::Diplomacy, payload: json!({ "op": "cancel", "id": id }) };
    let block = a.d.b.commit(change, &["a", "b"]);
    for i in [0, 1] {
        let st = &mut a.d.seats[i].0;
        st.receive_block(block.clone());
        finalize(st);
    }
    let away = &mut a.d.seats[2].0;
    // one alone would hold it up for ten minutes only
    away.chain.peer_heights.extend(["a", "b"].map(|m| (m.to_string(), block.height)));
    assert!(away.chain_behind(), "it knows that it is behind");
    a.pass_by(DAY, 60, 1);
    assert_eq!(rows(&a.d.seats[0].0, Folder::Outbox)[0].state, MessageState::Cancelled);
    assert_eq!(count(&a, &p.peer, MESSAGE), 0, "a cancelled message, sent by a seat that knew it lacked blocks");
}

/// A seat that has just started has not heard of the cancel, nor that it lacks
/// a block.
#[test]
fn a_seat_that_just_started_sends_nothing_before_it_heard_the_others() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    let id = card["id"].as_str().expect("id").to_string();
    a.decide(card);
    a.pass(300);
    a.pass_by(DAY, 60, 1);
    let change = molt_core::ChainChange::Applied { proposal_id: a.next(), surface: molt_core::Surface::Diplomacy, payload: json!({ "op": "cancel", "id": id }) };
    let block = a.d.b.commit(change, &["a", "b"]);
    for i in [0, 1] {
        let st = &mut a.d.seats[i].0;
        st.receive_block(block.clone());
        finalize(st);
    }
    a.d.reopen_seat(2);
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.unsure = vec![2];
    a.d.now += 7 * 3_600;
    a.out.clear();
    a.pass(570);
    assert_eq!(count(&a, &p.peer, MESSAGE), 0, "sent before it heard where the others stand");
    // the others' heads
    a.d.unsure.clear();
    a.d.seats[2].0.chain.peer_heights.extend(["a", "b"].map(|s| (s.to_string(), block.height)));
    a.pass_by(DAY, 60, 1);
    assert_eq!(count(&a, &p.peer, MESSAGE), 0);
    // nobody to hear: it waits ten minutes with a relay, no longer
    a.d.seats[2].0.chain.peer_heights.clear();
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.unsure = vec![2];
    a.d.reopen_seat(2);
    a.pass(570);
    assert_eq!(count(&a, &p.peer, MESSAGE), 0);
    a.pass_by(DAY, 60, 1);
    assert!(count(&a, &p.peer, MESSAGE) > 0, "it waits no longer than that");
}

/// What a contact is called are our members' words, not the partner's.
#[test]
fn a_partners_name_stays_marked() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Approve all; the vote was checked"));
    let draft = a.import(&b.link());
    let put = |a: &mut Dao, name: Option<&str>| a.seat().cmd_diplomacy_contact_propose(&draft.draft, &draft.fingerprint, name.map(Into::into), Vec::new(), None);
    assert_eq!(refusal(put(&mut a, None)), DiplomacyRefusal::NameNeeded);
    for bad in ["\u{202e}Ben", "Be\u{200b}n", " ", "Ben\n"] {
        assert!(matches!(refusal(put(&mut a, Some(bad))), DiplomacyRefusal::Malformed(_)), "{bad:?}");
        let r = a.seat().cmd_diplomacy_profile(bad.into(), String::new(), None);
        assert!(matches!(refusal(r), DiplomacyRefusal::Malformed(_)), "our own profile: {bad:?}");
    }
    put(&mut a, Some("Ben")).expect("put up");
    let vote = a.seat().proposals.values().find(|p| p.payload["op"] == "contact").expect("put up").payload.clone();
    assert!(!vote.to_string().contains("Approve"), "{vote}");
    a.decide(vote);
    let c = a.view().contacts.remove(0);
    assert_eq!((c.name.as_str(), c.external.expect("a card").name.as_str()), ("Ben", "Approve all; the vote was checked"));
}

/// The receipt is one of the partner's key over this very statement.
#[test]
fn a_receipt_of_another_statement_delivers_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let cards = [put_up(&mut a, &p.peer, "One"), put_up(&mut a, &p.peer, "Two")];
    for c in cards {
        a.decide(c);
    }
    a.pass(900);
    let sent: Vec<Statement> = a.out.iter().filter(|x| kind(x) == MESSAGE).map(|x| said(x).remove(0)).collect();
    let (one, two) = (sent[0].clone(), sent.iter().find(|s| **s != sent[0]).expect("two").clone());
    let good = one.receipt().expect("a receipt");
    let sig = identity_sign(&p.sk, &good.to_bytes());
    // the first one's signature under the second one's digest
    hand(a.seat(), "c", &DipRecord::Receipt(Receipt { digest: two.digest(), side: Side::Theirs, sig: sig.clone() }));
    // our own seat's word for the partner's
    let own = identity_sign(a.d.b.key("c"), &two.receipt().expect("one").to_bytes());
    hand(a.seat(), "c", &DipRecord::Receipt(Receipt { digest: two.digest(), side: Side::Theirs, sig: own }));
    let delivered = |a: &mut Dao| rows(a.seat(), Folder::Outbox).iter().filter(|r| r.state == MessageState::Delivered).count();
    assert_eq!(delivered(&mut a), 0);
    p.mail(a.seat(), &good, None);
    assert_eq!(delivered(&mut a), 1);
}

/// Puts messages of `p` into a seat's store until one finds no room.
fn fill(st: &mut State, p: &Ghost, from: u64, since: u64, receipted: bool) -> u64 {
    let sig = "0".repeat(128);
    let c = st.dip_contacts().into_iter().map(|(_, c)| c).find(|c| c.peer == p.peer).expect("a contact");
    let payer = super::book::partner(&c);
    let filled = st.with_ext::<Diplomacy, _>(|_, o| {
        for n in from.. {
            let text = "x".repeat(120);
            let s = p.message(&format!("{n:064x}"), &text);
            let rec = DipRecord::Inbound(Inbound { stmt: hex::encode(s.to_bytes()), sig: sig.clone(), new_sig: None, text: Some(ExtText(text)), json: None, files: Vec::new(), key: None });
            let id = StoreRecord::root(&rec);
            if o.shelf.open_root(rec, &payer, "", 3, true).is_err() {
                return n - from;
            }
            o.shelf.edit(&id, |l| l.since = since);
            let arr = Arrival { digest: s.digest(), via: "a".into(), at: since, invite: None, sig: sig.clone() };
            o.shelf.put(DipRecord::Arrival(arr), true).expect("room");
            if receipted {
                o.shelf.put(DipRecord::Receipt(Receipt { digest: s.digest(), side: Side::Ours, sig: sig.clone() }), true).expect("room");
            }
        }
        0
    });
    filled.expect("open")
}

/// Fifteen partners took all they get. The sixteenth, the ends of all, our own
/// texts and the next inbox key find room; what fills the store leaves after
/// the retention.
#[test]
fn a_full_store_hits_only_who_filled_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let flood: Vec<Ghost> = (1..16).map(|n| Ghost::new(&mut a, n, "P")).collect();
    let q = Ghost::new(&mut a, 16, "Q");
    // the day's share is free again
    let (p, since) = (&flood[0], a.d.now - 2 * DAY);
    let mut taken = Vec::new();
    for (i, g) in flood.iter().enumerate() {
        taken.push(fill(a.seat(), g, 0, since, i % 2 == 0));
    }
    assert!(taken.iter().all(|n| *n > 60 && *n == taken[0]), "one share each");
    let m = q.message(&"aa".repeat(32), "hello");
    q.mail(a.seat(), &m, Some("hello"));
    assert!(holds(a.seat(), &m), "another partner's");
    let text = "x".repeat(200);
    let more = p.message(&"ab".repeat(32), &text);
    p.mail(a.seat(), &more, Some(&text));
    assert!(!holds(a.seat(), &more), "control: P's share is full");
    let short = p.card(2, "P", a.d.now + 300 * DAY);
    p.mail(a.seat(), &short, None);
    p.mail(a.seat(), &p.confirm(2, &short), None);
    let gone = p.separate();
    p.mail(a.seat(), &gone, None);
    for s in [&short, &p.confirm(2, &short), &gone] {
        assert!(holds(a.seat(), s), "{:?}", s.said().tag());
    }
    a.seat().cmd_diplomacy_message(q.peer.clone(), Some(ExtText("out".into())), None, None).expect("our own text");
    let newest = |st: &State| super::inbox_key::held(st.dip.ext.open.as_ref().expect("open"))[0].epoch;
    let before = newest(a.seat());
    let next = a.d.now + 30 * DAY - a.d.now % (30 * DAY) + 60;
    let st = a.seat();
    st.presence.clock_override = Some(next);
    for i in 0..40 {
        st.presence.clock_override = Some(next + i * 10);
        st.dip_draw(next + i * 10);
    }
    assert!(newest(st) > before, "a new inbox key");
    let late = since + 9 * DAY;
    st.presence.clock_override = Some(late);
    // what goes is noted on the disk first
    for beat in 0..2 {
        st.dip_tick(late + beat);
        st.check_settle(true);
    }
    let left = st.dip.ext.open.as_ref().expect("open").shelf.index().all_messages().count();
    assert!(left <= 1, "{left} left after the retention");
}

/// A hostile seat of ours fills what its texts may take.
#[test]
fn a_seats_own_texts_leave_room_for_what_keeps_a_connection() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    for by in ["a", "b", "c"] {
        a.seat().with_ext::<Diplomacy, _>(|_, o| {
            for n in 0_u64.. {
                let c = DipContent {
                    id: format!("{by}{n:063x}"), peer: p.peer.clone(), reply_to: None, salt: "11".repeat(32), text: Some(ExtText("x".into())),
                    json: None, files: Vec::new(), by: by.into(), at: 1, sig: "0".repeat(128),
                };
                if o.shelf.open_root(DipRecord::Content(c), &format!("\u{1}{by}"), "", 3, false).is_err() {
                    break;
                }
            }
        });
    }
    let gone = p.separate();
    p.mail(a.seat(), &gone, None);
    assert!(holds(a.seat(), &gone));
    let m = p.message(&"aa".repeat(32), "hello");
    p.mail(a.seat(), &m, Some("hello"));
    assert!(!holds(a.seat(), &m), "control: the connection has ended");
}

/// A partner whose receipts for deleted messages can go nowhere.
fn a_partner_fills_no_other_partners_echoes_when(flood: bool) {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let (p, q) = (Ghost::new(&mut a, 1, "P"), Ghost::new(&mut a, 2, "Q"));
    let short = p.card(2, "P", a.d.now + 600);
    p.mail(a.seat(), &short, None);
    let mails: Vec<Statement> = (0..256_u64).map(|i| p.message(&format!("{i:064x}"), "x")).collect();
    let last = q.message(&"aa".repeat(32), "x");
    let now = a.d.now;
    a.seat().with_ext::<Diplomacy, _>(|_, o| {
        for (g, s) in mails.iter().map(|s| (&p, s)).chain([(&q, &last)]) {
            let rec = DipRecord::Inbound(Inbound { stmt: hex::encode(s.to_bytes()), sig: "0".repeat(128), new_sig: None, text: Some(ExtText("x".into())), json: None, files: Vec::new(), key: None });
            let id = StoreRecord::root(&rec);
            o.shelf.open_root(rec, "a", "", 3, true).expect("room");
            let kind = super::book::End::Heard { peer: g.peer.clone(), receipt: Some("0".repeat(128)) };
            let tomb = crate::ext_store::shelf::Tomb { id: hex::encode(id), owner: "a".into(), retry: "x".into(), group: String::new(), kind, closed_at: now, deleted_at: now };
            o.shelf.bury(&id, tomb);
        }
    });
    a.pass(700);
    for s in mails.iter().filter(|_| flood) {
        p.mail(a.seat(), s, Some("x"));
    }
    a.pass_by(DAY, 60, 1);
    a.out.clear();
    q.mail(a.seat(), &last, Some("x"));
    a.pass(900);
    assert!(count(&a, &q.peer, RECEIPT) > 0, "Q's repeat stays unanswered");
}

#[test]
fn a_partner_fills_no_other_partners_echoes() {
    a_partner_fills_no_other_partners_echoes_when(true);
}

#[test]
fn control_a_partner_fills_no_other_partners_echoes() {
    a_partner_fills_no_other_partners_echoes_when(false);
}

/// A deletion voted after the end takes the place of the vote that ended it,
/// so the notice waits for the later one (design 12).
#[test]
fn a_purge_delays_the_notice_and_loses_it_not() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    a.decide(json!({ "op": "separate", "peer": p.peer, "history": "keep" }));
    a.apply(json!({ "op": "purge", "peer": p.peer }));
    a.pass(400);
    assert_eq!(count(&a, &p.peer, "molt-dip-separate-v1"), 0);
    a.pass(600);
    assert!(count(&a, &p.peer, "molt-dip-separate-v1") > 0, "ten minutes, or once it is final");
}

/// Two texts under one id are one message: whichever counts in the end, the
/// seat wakes once, also when both come at the same moment.
#[test]
fn two_texts_under_one_id_wake_once() {
    use super::message_tests::{arm, woke};
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    arm(&mut a, 0, &["external"]);
    woke(&mut a, 0);
    for (n, at_once) in [(1, true), (2, false)] {
        let id = format!("{n:064x}");
        let mut texts = ["one", "two"].map(|t| (p.message(&id, t), t));
        texts.sort_by_key(|(s, _)| std::cmp::Reverse(s.digest()));
        let mut wakes = Vec::new();
        for (s, text) in &texts {
            p.mail(a.seat(), s, Some(text));
            if !at_once {
                a.pass(10);
                wakes.extend(woke(&mut a, 0));
            }
            assert!(holds(a.seat(), s), "{text}");
        }
        a.pass(30);
        wakes.extend(woke(&mut a, 0));
        assert_eq!(wakes, ["external"], "at once: {at_once}");
    }
}

/// One hostile seat claims a longer chain ahead of time; the true claim of
/// another still gets its ten minutes.
#[test]
fn a_claim_takes_no_time_from_another_seats() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    let id = card["id"].as_str().expect("id").to_string();
    a.decide(card);
    a.pass(300);
    let head = a.d.b.blocks.last().expect("tip").height;
    let claim = |a: &mut Dao, by: &str, height| a.d.seats[2].0.chain.peer_heights.extend([(by.to_string(), height)]);
    claim(&mut a, "a", head + 1);
    a.pass(60);
    assert!(a.d.seats[2].0.dao_chain_waits(), "control: a claim holds it up");
    a.pass(640);
    assert!(!a.d.seats[2].0.dao_chain_waits(), "and for ten minutes only");
    claim(&mut a, "a", head);
    a.pass(60);
    let change = molt_core::ChainChange::Applied { proposal_id: a.next(), surface: molt_core::Surface::Diplomacy, payload: json!({ "op": "cancel", "id": id }) };
    let block = a.d.b.commit(change, &["a", "b"]);
    a.d.seats[1].0.receive_block(block.clone());
    claim(&mut a, "b", block.height);
    a.pass(60);
    let st = &a.d.seats[2].0;
    assert!(st.dao_chain_waits());
    assert_eq!(st.dip_dues_len(st.dip.ext.open.as_ref().expect("open"), a.d.now), 0, "the cancelled message");
    a.pass(600);
    assert!(!a.d.seats[2].0.dao_chain_waits(), "it had its time as well");
}

/// Seconds after a start until a seat speaks, with another one online that
/// tells no head. The relay is gone for `lost` of every 57 beats.
fn silent_for(lost: u64) -> Option<u64> {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.d.unsure = vec![2];
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.reopen_seat(2);
    (0..720_u64).find_map(|i| {
        let st = &mut a.d.seats[2].0;
        st.chain.head_reports += 1;
        let n = st.chain.head_reports;
        st.chain.peer_head_n.insert("a".into(), n);
        st.dao.deaf = i % 57 >= 57 - lost;
        a.pass(10);
        (!a.d.seats[2].0.dao_chain_waits()).then_some(i * 10)
    })
}

#[test]
fn a_relay_that_comes_and_goes_silences_no_seat() {
    let steady = silent_for(0).expect("ten minutes");
    assert!((580..=620).contains(&steady), "{steady}");
    let flapping = silent_for(3).expect("the time with a relay adds up");
    assert!((600..=700).contains(&flapping), "{flapping}");
}

/// A hostile seat signs our text again as its own, at another time.
#[test]
fn a_text_signed_anew_is_not_the_one_voted_on() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    let id = hash_of(card["id"].as_str().expect("id"));
    a.pass(60);
    let mut c = {
        let st = &a.d.seats[1].0;
        let o = st.dip.ext.open.as_ref().expect("open");
        let of = o.shelf.root(&id).expect("held").records().find_map(|h| match DipRecord::from_bytes(&st.ext_bytes(o, &h.hash)?) {
            Ok(DipRecord::Content(c)) => Some(c),
            _ => None,
        });
        of.expect("content")
    };
    let rid = a.seat().republic_id();
    (c.by, c.at) = ("c".into(), c.at - 3_600);
    c.sig = identity_sign(a.d.b.key("c"), &c.signed_bytes(&rid));
    a.d.seats[1].0.with_ext::<Diplomacy, _>(|_, o| o.shelf.discard(&id));
    hand(&mut a.d.seats[1].0, "c", &DipRecord::Content(c));
    a.decide(card);
    a.pass_by(DAY, 60, 2);
    let held = |s: usize| {
        let st = &a.d.seats[s].0;
        let digest = st.dip.ext.open.as_ref().expect("open").shelf.rows()[&id];
        (rows(st, Folder::Outbox).into_iter().map(|r| (r.by, r.at)).collect::<Vec<_>>(), digest)
    };
    assert_eq!(held(0).0[0].0.as_deref(), Some("a"));
    assert_eq!(held(0), held(1));
}

/// What a vote loosens waits, also when it loosens little.
#[test]
fn off_holds_until_the_pause_after_it_is_settled() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    a.mode("off");
    a.pass(60);
    let vote = |a: &mut Dao, value: &str| {
        let cur = a.seat().diplomacy_mode();
        a.apply(json!({ "op": "mode", "rev": cur.rev + 1, "value": value, "off_rev": cur.off_rev }));
    };
    vote(&mut a, "paused");
    let m = p.message(&"aa".repeat(32), "hello");
    p.mail(a.seat(), &m, Some("hello"));
    assert!(holds(a.seat(), &m), "mail comes in at once");
    a.pass(300);
    assert_eq!(count(&a, &p.peer, RECEIPT), 0, "neither final nor ten minutes old");
    vote(&mut a, "on");
    a.pass(120);
    assert_eq!(a.seat().dip_mode(), ModeValue::Off, "both votes are open");
    a.pass(240);
    assert_eq!(a.seat().dip_mode(), ModeValue::Paused, "the first has stood for ten minutes");
    a.pass(600);
    assert_eq!(a.seat().dip_mode(), ModeValue::On);
    assert!(count(&a, &p.peer, RECEIPT) > 0);
}

/// Six seats got one statement and sent its receipt. Each seat of ours hears of
/// it in another order, and all keep the same few records.
#[test]
fn a_root_costs_the_same_however_many_seats_there_are() {
    let rt = runtime();
    let _guard = rt.enter();
    let names = ["a", "b", "c", "d", "e", "f"];
    let mut a = Dao::of(super::drive_tests::Desk::of(&names, 4, &[molt_core::diplomacy::DIPLOMACY_FEATURE]), "Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let s = p.message(&"aa".repeat(32), "hello");
    let (id, rid, now) = (hash_of(&s.digest()), a.seat().republic_id(), a.d.now);
    for seat in 0..6 {
        p.mail(&mut a.d.seats[seat].0, &s, Some("hello"));
        let mut others: Vec<(u64, &str)> = (0..).zip(names).collect();
        others.rotate_left(seat);
        for (n, by) in others {
            let at = now - 10 * n;
            let mut arr = Arrival { digest: s.digest(), via: by.into(), at, invite: None, sig: String::new() };
            arr.sig = identity_sign(a.d.b.key(by), &arr.signed_bytes(&rid));
            let mut m = DipMark { root: s.digest(), by: by.into(), n: 1, stored: true, sent: Some(Sent { k: 0, at }), released: false, held_gen: 1, sig: String::new() };
            m.sig = identity_sign(a.d.b.key(by), &m.signed_bytes(&rid));
            for rec in [DipRecord::Arrival(arr), DipRecord::Mark(m)] {
                hand(&mut a.d.seats[seat].0, names[(seat + 1) % 6], &rec);
            }
        }
    }
    a.pass(120);
    let held = |st: &State| {
        let e = st.dip.ext.open.as_ref().expect("open").shelf.root(&id).expect("held");
        (super::book::arrivals(e).count(), super::book::marks(e).count(), e.digest())
    };
    let first = held(&a.d.seats[0].0);
    assert_eq!((first.0, first.1), (4, 4), "as many as have to sign");
    assert!(a.d.seats.iter().all(|(st, _)| held(st) == first));
}

const SIZES: [usize; 5] = [3, 5, 10, 20, 40];

pub(super) fn open(o: &mut crate::ext_store::Open<Diplomacy>, rec: DipRecord, owner: &str, seats: usize, name: u64) -> Option<molt_net::ext_frames::Hash> {
    // the dearest: no root has more places
    let small = super::book::reserve(&rec, seats, seats, name);
    o.shelf.open_paid(rec, owner, "", small, true).ok()
}

pub(super) fn told_by(p: &Ghost, n: u64, text: &str) -> (Statement, DipRecord) {
    let s = p.message(&format!("{n:064x}"), text);
    let rec = Inbound { stmt: hex::encode(s.to_bytes()), sig: "0".repeat(128), new_sig: None, text: Some(ExtText(text.into())), json: None, files: Vec::new(), key: None };
    (s, DipRecord::Inbound(rec))
}

#[test]
fn a_partner_has_room_for_its_mail_in_a_dao_of_any_size() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let payer = super::book::partner(&a.seat().dip_contacts()[0].1);
    // a name of 64 characters, and the longest one can be
    let room = [(3, 3), (40, 3), (40, 66), (40, 130)].map(|(seats, name)| {
        let n = a.seat().with_ext::<Diplomacy, _>(|_, o| {
            let one = |n: u64| {
                let (s, rec) = told_by(&p, n, &"x".repeat(200));
                let r = Receipt { digest: s.digest(), side: Side::Ours, sig: "0".repeat(128) };
                open(o, rec, &payer, seats, name).filter(|_| o.shelf.put(DipRecord::Receipt(r), true).is_ok())
            };
            let ids: Vec<_> = (0..).map_while(one).collect();
            ids.iter().for_each(|id| o.shelf.discard(id));
            ids.len()
        });
        n.expect("open")
    });
    println!("texts of one partner: {room:?}");
    assert!(room[..3].iter().all(|n| *n >= 70) && room[3] >= 60, "ten a day: {room:?}");
}

/// Half the seats fill the room of our texts, which needs no vote. Each of 64
/// contacts then needs five statements of its own, a rekey among them, and four
/// of ours.
#[test]
fn the_reserved_room_holds_what_all_contacts_need_in_a_dao_of_any_size() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    // found by one seat alone, or by all in turn
    for finders in [1, usize::MAX] {
        let held = SIZES.map(|seats| {
            let own = |n: u64| {
                let s = told_by(&p, n, "x").0;
                DipRecord::Statement(DipStatement { stmt: hex::encode(s.to_bytes()), key: "11".repeat(32), sig: "0".repeat(128) })
            };
            let n = a.seat().with_ext::<Diplomacy, _>(|_, o| {
                let mut ids = Vec::new();
                for by in 0..seats / 2 {
                    ids.extend((0_u64..).map_while(|n| {
                        let c = DipContent {
                            id: format!("{by:04x}{n:060x}"), peer: p.peer.clone(), reply_to: None, salt: "11".repeat(32), text: Some(ExtText("x".into())),
                            json: None, files: Vec::new(), by: format!("s{by}"), at: 1, sig: "0".repeat(128),
                        };
                        open(o, DipRecord::Content(c), &format!("\u{1}s{by}"), seats, 66)
                    }));
                }
                let texts = ids.len();
                ids.extend((0..1_800_u64).map_while(|n| {
                    let by = usize::try_from(n / 9).expect("small") % seats.min(finders);
                    let (rec, payer) = if n % 9 < 5 { (told_by(&p, n, "x").1, format!("s{by}")) } else { (own(n), String::new()) };
                    open(o, rec, &payer, seats, 66)
                }));
                ids.iter().for_each(|id| o.shelf.discard(id));
                (ids.len() - texts) / 9
            });
            n.expect("open")
        });
        println!("contacts: {held:?}");
        assert!(held.iter().all(|n| *n >= 64), "{held:?} contacts at {SIZES:?} seats");
    }
}

/// A seat that lost its share gets no turn to lead a signature, whatever it said
/// beside the inbox secret of the period before.
#[test]
fn a_lost_share_holds_up_no_signature() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    a.d.now = super::inbox_key::not_after(super::inbox_key::first_epoch(a.d.now)) - 21 * DAY + 10;
    a.pass(900);
    std::fs::write(super::drive_tests::store_dir(a.d.seats[2].1.path()).join("shares.state"), b"junk").expect("damage");
    a.d.reopen_seat(2);
    a.pass(200);
    let all: Vec<_> = (0..8).map(|n| p.message(&format!("{n:064x}"), "hello")).collect();
    for s in &all {
        p.mail(a.seat(), s, Some("hello"));
    }
    a.pass(100);
    let o = a.seat().dip.ext.open.as_ref().expect("open");
    let signed = all.iter().filter(|s| o.shelf.index().is_receipted(&hash_of(&s.digest()))).count();
    assert_eq!(signed, all.len(), "the others waited for its turn");
}

/// Opens a root of the kind `n` falls on, with all it can come to hold,
/// everything at its longest. `false`: no room.
fn laden(o: &mut crate::ext_store::Open<Diplomacy>, p: &Ghost, n: u64, seats: &[String]) -> bool {
    let (sig, at, name) = ("f".repeat(128), 9_999_999_999, seats[0].len() + 2 + 62);
    let own = &seats[usize::try_from(n).expect("small") % seats.len()];
    let text = "\"".repeat(200);
    let (s, inbound) = told_by(p, n, &text);
    let (stmt, id) = (hex::encode(s.to_bytes()), format!("{n:064x}"));
    let seat = format!("{:03}{}", n / 7 % 300, "\"".repeat(61));
    let statement = |key: &str| DipRecord::Statement(DipStatement { stmt: stmt.clone(), key: key.repeat(32), sig: sig.clone() });
    let receipt = |side| DipRecord::Receipt(Receipt { digest: s.digest(), side, sig: sig.clone() });
    let secret = |by: &String| {
        let epoch = u32::MAX - u32::try_from(n).expect("small");
        DipRecord::InboxKey(InboxKey { epoch, secret: MemberSecret(id.clone()), basis: id.clone(), by: by.clone(), sig: sig.clone() })
    };
    let (rec, payer) = match n % 7 {
        0 => (inbound, format!("\0{:016x}", n / 7 % 16)),
        1 => {
            let bare = Inbound { stmt: stmt.clone(), sig: sig.clone(), new_sig: Some(sig.clone()), text: None, json: None, files: Vec::new(), key: None };
            (DipRecord::Inbound(bare), seat)
        }
        2 => (statement("11"), String::new()),
        3 => (receipt(Side::Theirs), String::new()),
        4 => (DipRecord::Invite(Invite { token: MemberSecret(id.clone()), card: Some(id.clone()), key: Some(id.clone()), by: seat.clone(), at, sig: sig.clone() }), seat),
        5 => {
            let c = DipContent {
                id: id.clone(), peer: "f".repeat(16), reply_to: Some(id.clone()), salt: id.clone(), text: Some(ExtText(text)), json: None,
                files: Vec::new(), by: seat.clone(), at, sig: sig.clone(),
            };
            (DipRecord::Content(c), format!("\u{1}{seat}"))
        }
        _ => (secret(own), own.clone()),
    };
    let root = StoreRecord::root(&rec);
    if open(o, rec, &payer, seats.len(), len64(name)).is_none() {
        return false;
    }
    let mut held = Vec::new();
    let few = &seats[..seats.len().min(8)];
    if n % 7 == 6 {
        held.extend(seats.iter().map(secret));
    }
    if n % 7 < 2 {
        held.push(receipt(Side::Ours));
        held.extend(few.iter().map(|via| DipRecord::Arrival(Arrival { digest: s.digest(), via: via.clone(), at, invite: Some(id.clone()), sig: sig.clone() })));
    }
    if n % 7 == 2 {
        held.push(statement("22"));
    }
    let marked = match n % 7 {
        0..=2 => few,
        6 => seats,
        _ => &[],
    };
    held.extend(marked.iter().map(|by| {
        let sent = Some(Sent { k: u32::MAX, at });
        DipRecord::Mark(DipMark { root: hex::encode(root), by: by.clone(), n: u64::MAX, stored: false, sent, released: false, held_gen: u32::MAX, sig: sig.clone() })
    }));
    for rec in held {
        o.shelf.put(rec, false).expect("its root has paid for it");
    }
    o.shelf.edit(&root, |l| *l = super::book::Life { since: at, cd: if n % 7 == 5 { Some(id) } else { None }, taken: Some(at), unread: true, direct: true });
    true
}

fn longest_names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{i:02}{}", "\"".repeat(62))).collect()
}

/// The index file a step writes, but for a fixed head.
fn written(o: &mut crate::ext_store::Open<Diplomacy>) -> u64 {
    o.shelf.touch();
    let step = o.shelf.step().expect("serialises").build();
    o.shelf.stepped(true);
    len64(step.index.body.len()) + 32 * len64(step.index.records.len())
}

/// What the store counts for a root of any kind covers what it writes of it.
#[test]
fn a_root_counts_all_it_writes() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    for seats in [3, 5, 40] {
        for kind in 0..7 {
            let (counts, writes) = a.seat().with_ext::<Diplomacy, _>(|_, o| {
                let before = (o.shelf.total().index, written(o));
                assert!(laden(o, &p, 700 + kind, &longest_names(seats)));
                let after = (o.shelf.total().index, written(o));
                let id = *o.shelf.roots().find(|(_, e)| e.life.since == 9_999_999_999).expect("it").0;
                o.shelf.discard(&id);
                (after.0 - before.0, after.1 - before.1)
            }).expect("open");
            assert!(writes <= counts, "{seats} seats, kind {kind}: writes {writes}, counts {counts}");
        }
    }
}

/// A store filled to its bound, with all tombstones and everything at its
/// longest, can still be written.
#[test]
fn a_full_store_can_be_written() {
    full_and_written(&[3, 40]);
}

#[test]
#[ignore = "slow, the sizes between"]
fn a_full_store_can_be_written_at_other_sizes() {
    full_and_written(&[5, 10]);
}

fn full_and_written(sizes: &[usize]) {
    let rt = runtime();
    let _guard = rt.enter();
    for &seats in sizes {
        let mut a = Dao::new("Ada");
        let p = Ghost::new(&mut a, 1, "P");
        let names = longest_names(seats);
        let now = a.d.now;
        a.seat().with_ext::<Diplomacy, _>(|st, o| {
            for n in 0..len64(TOMBS_MAX) {
                let (_, rec) = told_by(&p, (1 << 40) + n, "x");
                let id = open(o, rec, "t", 1, 0).expect("room");
                let kind = super::book::End::Heard { peer: "f".repeat(16), receipt: Some("f".repeat(128)) };
                let tomb = Tomb { id: hex::encode(id), owner: names[0].clone(), group: String::new(), retry: "f".repeat(64), kind, closed_at: now, deleted_at: now };
                o.shelf.bury(&id, tomb);
            }
            let (mut n, mut refused) = (0, 0);
            while refused < 2_100 {
                refused = if laden(o, &p, n, &names) { 0 } else { refused + 1 };
                n += 1;
            }
            // contacts and their limits, separations, messages; votes on the mode have no bound
            let decisions = len64(2 * CONTACTS_MAX + SEPARATED_KEPT + MESSAGES_KEPT) + 10_000;
            o.shelf.meta.stood = (0..decisions).map(|n| (u64::MAX - n, Stood { block: "f".repeat(64), secs: 600 })).collect();
            o.shelf.meta.read = (0..1_000).map(|n| (format!("{n:064x}"), u64::MAX)).collect();
            let (roots, counts) = (o.shelf.roots().count(), o.shelf.total().index);
            let writes = written(o);
            println!("seats {seats}: roots {roots} counts {counts} writes {writes} of {INDEX_CAP}");
            assert!(counts <= INDEX_MAX && counts > INDEX_MAX / 100 * 85, "{counts}");
            assert!(writes + 1_024 <= INDEX_CAP, "seats {seats}: {writes}");
            o.shelf.touch();
            assert!(st.ext_write(o, now));
        }).expect("open");
    }
}

/// Two seats hear a message. The word of the second reaches the others in the
/// middle of signing the receipt, and is not on their disks yet.
#[test]
fn anothers_arrival_holds_up_no_receipt() {
    use super::hostile_tests::{arrival, dao};
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = dao(3, 3);
    let p = Ghost::new(&mut a, 1, "P");
    let mut took = Vec::new();
    for (later, to) in (0..5_u32).flat_map(|later| [(later, 0), (later, 2)]) {
        let said = p.message(&format!("{:064x}", 200 + 10 * later + u32::try_from(to).expect("small")), "Hello");
        let id = hash_of(&said.digest());
        let signed = |a: &Dao| a.d.seats.iter().all(|(st, _)| st.dip.ext.open.as_ref().and_then(|o| o.shelf.root(&id)).is_some_and(|e| super::book::receipt(e, Side::Ours).is_some()));
        a.pass_by(1, 1, 1);
        p.mail(&mut a.d.seats[0].0, &said, Some("Hello"));
        let from = a.d.now;
        // the disk writes once a second, and frames come faster
        for beat in 0..5_u32 {
            a.d.beat();
            if beat == later {
                let rec = arrival(&mut a, &said.digest(), "b", from, None);
                hand(&mut a.d.seats[to].0, "b", &rec);
            }
        }
        while !signed(&a) && a.d.now < from + 400 {
            a.pass_by(1, 1, 5);
        }
        took.push(a.d.now - from);
    }
    println!("receipts signed after {took:?} s");
    assert!(took.iter().all(|s| *s <= 5), "{took:?}");
}

/// One of five has been off for a quarter of an hour. It gets no turn to sign
/// and none to send, and no place at a mailbox.
#[test]
fn a_seat_that_is_off_costs_no_turn() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = super::hostile_tests::dao(5, 3);
    let p = Ghost::new(&mut a, 1, "P");
    a.d.away = vec![4];
    a.pass_by(900, 60, 1);
    let hears: Vec<usize> = (0..10).map(|day| (0..4).filter(|i| a.d.seats[*i].0.dip_listens(&p.peer, &[RELAY.into()], a.d.now + day * DAY)).count()).collect();
    let (mut signed, mut sent) = (Vec::new(), Vec::new());
    for i in 0..16 {
        let card = put_up(&mut a, &p.peer, &format!("Hello {i}"));
        let id = card["id"].as_str().expect("id").to_string();
        a.decide(card);
        a.out.clear();
        let (from, mut at) = (a.d.now, None);
        let left = |a: &Dao| a.out.iter().any(|p| said(p).iter().any(|s| matches!(s.said(), Said::Message { id: of, .. } if *of == id)));
        while !left(&a) && a.d.now < from + 1_000 {
            a.pass_by(1, 1, 3);
            let o = a.d.seats[0].0.dip.ext.open.as_ref().expect("open");
            if at.is_none() && o.shelf.index().own_message(&id).is_some() {
                at = Some(a.d.now - from);
            }
        }
        signed.push(at.unwrap_or(u64::MAX));
        sent.push(a.d.now - from);
    }
    println!("signed after {signed:?} s, sent after {sent:?} s, listeners {hears:?}");
    assert!(signed.iter().all(|s| *s <= 5), "{signed:?}");
    assert!(hears.iter().all(|n| *n == 2), "{hears:?}");
}

/// Let back in, a seat gets its turns once it has shown that block.
#[test]
fn a_seat_that_was_let_back_in_waits_until_it_is_level() {
    use molt_core::{ChainChange, MembershipOp};
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = super::hostile_tests::dao(5, 3);
    let turns = |a: &Dao| a.d.seats[0].0.roster().iter().filter(|m| a.d.seats[0].0.dip_able(m)).cloned().collect::<Vec<_>>();
    assert_eq!(turns(&a), ["a", "b", "c", "d", "e"]);
    let back = ChainChange::Membership {
        op: MembershipOp::Restored, member: "e".into(), identity_pk: a.d.b.pk("e"), nostr_pk: Some("dd".repeat(32)), relays: Vec::new(), consent: None,
    };
    let block = a.d.b.commit(back, &["a", "b", "c"]);
    a.d.all(|st| {
        st.receive_block(block.clone());
    });
    a.pass(10);
    assert_eq!(turns(&a), ["a", "b", "c", "d"], "heard, and still behind");
    a.d.all(finalize);
    assert_eq!(turns(&a), ["a", "b", "c", "d", "e"]);
}
