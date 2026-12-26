// SPDX-License-Identifier: GPL-3.0-or-later

//! Messages between two connected DAOs, and the end of the connection.

use std::os::unix::fs::PermissionsExt;

use molt_core::diplomacy::{ContactState, DiplomacyRefusal, Folder, History, MessageState, MessageView, Said, Statement, VoidReason};
use molt_core::ext_store::ExtText;
use molt_core::vault::SecretBytes;
use molt_core::wake::{PartnerNews, WakeAction};
use molt_core::{GatedEffect, MoltError, Reply};
use serde_json::{json, Value};

use super::contact_tests::{connected, find, refusal, said, Dao};
use super::drive_tests::runtime;
use super::post::Parcel;
use crate::ext_store::shelf::hash_of;

const DAY: u64 = 86_400;

pub(super) fn peer(d: &mut Dao) -> String {
    let all = d.view().contacts;
    all.iter().find(|c| c.state == ContactState::Active).unwrap_or(&all[0]).peer.clone()
}

/// Puts a text up; the payload of its card.
pub(super) fn put_up(d: &mut Dao, text: &str, reply_to: Option<&str>) -> Value {
    let to = peer(d);
    d.seat().cmd_diplomacy_message(to, Some(ExtText(text.into())), None, reply_to).expect("put up");
    let cards = d.seat().proposals.iter().filter(|(_, p)| p.payload["op"] == "message");
    let card = cards.max_by_key(|(id, _)| **id).expect("a card").1.payload.clone();
    d.pass(10);
    card
}

pub(super) fn say(d: &mut Dao, text: &str) -> String {
    let card = put_up(d, text, None);
    d.decide(card.clone());
    card["id"].as_str().expect("id").to_string()
}

pub(super) fn listing(folder: Folder) -> super::Listing {
    super::Listing { folder, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 }
}

pub(super) fn rows_of(d: &Dao, seat: usize, folder: Folder) -> Vec<MessageView> {
    match d.d.seats[seat].0.cmd_diplomacy_list(&listing(folder)).expect("a page") {
        Reply::DiplomacyList(v) => v.rows,
        other => panic!("{other:?}"),
    }
}

pub(super) fn state(d: &Dao, id: &str) -> MessageState {
    rows_of(d, 0, Folder::Outbox).iter().find(|r| r.id == id).expect("listed").state
}

fn read(d: &mut Dao, id: &str) -> MessageView {
    match d.seat().cmd_diplomacy_read(id).expect("held") {
        Reply::DiplomacyMessage(m) => *m,
        other => panic!("{other:?}"),
    }
}

/// Both send what is due and hear each other, `rounds` times.
pub(super) fn talk(a: &mut Dao, b: &mut Dao, rounds: usize) {
    for _ in 0..rounds {
        a.pass(70);
        b.hear(a);
        b.pass(70);
        a.hear(b);
    }
}

/// A repeat that crossed a receipt gets one more; then all is said.
fn settle(a: &mut Dao, b: &mut Dao) {
    a.pass(900);
    b.pass(900);
    talk(a, b, 2);
    (a.out, b.out) = (Vec::new(), Vec::new());
}

fn kind(p: &Parcel) -> &'static str {
    said(p).last().expect("said").said().tag()
}

fn messages(d: &Dao) -> usize {
    d.out.iter().filter(|p| kind(p) == "molt-dip-message-v1").count()
}

/// Every write of a seat goes through this folder.
pub(super) fn disk(d: &Dao, seat: usize, works: bool) {
    let dir = find(d.d.seats[seat].1.path(), "diplomacy").with_file_name("tmp");
    let mode = if works { 0o700 } else { 0o500 };
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("mode");
}

#[test]
fn a_message_arrives_and_is_answered() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let long = "Good day. ".repeat(3_000);
    let card = put_up(&mut a, &long, None);
    let id = card["id"].as_str().expect("id").to_string();
    assert_eq!(read(&mut a, &id).state, MessageState::Proposed);
    let peer = a.view().contacts[0].peer.clone();
    for folder in [Folder::Outbox, Folder::History] {
        for seat in 0..3 {
            let q = super::Listing { peer: Some(peer.clone()), around: Some(id.clone()), ..listing(folder) };
            let Ok(Reply::DiplomacyList(v)) = a.d.seats[seat].0.cmd_diplomacy_list(&q) else { panic!("a page") };
            assert_eq!((v.total, v.rows), (0, vec![]), "an open proposal is in no list");
        }
    }
    a.pass(700);
    assert_eq!(messages(&a), 0, "nobody decided");
    a.decide(card);
    assert_eq!(state(&a, &id), MessageState::Signing);
    talk(&mut a, &mut b, 3);
    assert_eq!(state(&a, &id), MessageState::Delivered);
    for seat in 0..3 {
        let rows = rows_of(&b, seat, Folder::Inbox);
        assert_eq!(rows.len(), 1, "seat {seat}");
        let theirs = rows[0].external.as_ref().expect("a partner's");
        assert!(theirs.untrusted && theirs.text.as_ref().expect("text").0.len() < 1_000, "the start of it");
        assert!(rows[0].text.is_none() && !format!("{:?}", rows[0]).contains("Good day"));
    }
    let row = rows_of(&b, 0, Folder::Inbox).remove(0);
    let full = read(&mut b, &row.id).external.expect("a partner's").text.expect("text");
    assert_eq!(full.0, long);

    let answer = put_up(&mut b, "Thanks.", Some(&row.id));
    assert_eq!(answer["reply_to"], json!(id));
    b.decide(answer);
    talk(&mut a, &mut b, 3);
    let got = rows_of(&a, 0, Folder::Inbox).remove(0);
    assert_eq!(got.reply_to.as_deref(), Some(id.as_str()), "named as the outbox names it");
    // delivered: nothing more is said
    settle(&mut a, &mut b);
    a.pass_by(DAY, 60, 1);
    b.pass_by(DAY, 60, 1);
    let kinds = |d: &Dao| d.out.iter().map(kind).collect::<Vec<_>>();
    assert_eq!((kinds(&a), kinds(&b)), (vec![], vec![]));
}

#[test]
fn a_decided_message_waits_and_no_operator_hastens_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let card = put_up(&mut a, "Hello", None);
    let id = card["id"].as_str().expect("id").to_string();
    let block = a.apply(card);
    a.pass(300);
    let waits = a.seat().effects_waiting();
    assert!(waits.iter().any(|w| w.effect == GatedEffect::DiplomacySend && w.id == block.to_string()), "{waits:?}");
    assert!(matches!(a.seat().cmd_release_effects(), Ok(Reply::Released { count: 0 })));
    a.pass(120);
    assert_eq!((messages(&a), state(&a, &id)), (0, MessageState::Settling));
    a.pass(500);
    assert!(messages(&a) > 0, "ten minutes");
}

/// A seat that holds it in memory alone does not count.
#[test]
fn fewer_than_m_storing_seats_are_not_delivered() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let id = say(&mut a, "Hello");
    disk(&b, 1, false);
    disk(&b, 2, false);
    talk(&mut a, &mut b, 4);
    assert_eq!(state(&a, &id), MessageState::Sending, "one of three has it");
    let owed = |d: &Dao, seat: usize| d.d.seats[seat].0.dip.ext.open.as_ref().map(|o| o.shelf.index().owed.len());
    assert_eq!(owed(&b, 0), Some(1));
    // it comes again, and is still the one copy
    a.pass_by(3 * 3_600, 20, 1);
    assert!(messages(&a) > 0);
    b.hear(&mut a);
    b.pass(120);
    a.hear(&mut b);
    assert_eq!(state(&a, &id), MessageState::Sending);
    // a restart loses what was in memory
    disk(&b, 1, true);
    disk(&b, 2, true);
    b.d.reopen();
    b.pass(10);
    talk(&mut a, &mut b, 6);
    a.pass_by(7 * 3_600, 20, 1);
    talk(&mut a, &mut b, 3);
    assert_eq!(state(&a, &id), MessageState::Delivered);
    assert!((0..3).all(|s| rows_of(&b, s, Folder::Inbox).len() == 1));
}

#[test]
fn a_lost_receipt_makes_no_second_entry() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let id = say(&mut a, "Hello");
    a.pass(70);
    b.hear(&mut a);
    b.pass(400);
    let receipts = |d: &Dao| d.out.iter().filter(|p| kind(p) == "molt-dip-receipt-v1").count();
    assert_eq!(receipts(&b), 1, "by one seat, once");
    b.out.clear();
    b.pass_by(DAY, 60, 1);
    assert_eq!(b.out.len(), 0, "not before it is asked again");
    a.out.clear();
    a.pass_by(7 * 3_600, 20, 1);
    assert!(messages(&a) > 0, "it lacks the receipt");
    b.hear(&mut a);
    b.pass(400);
    assert!(receipts(&b) >= 1);
    a.hear(&mut b);
    assert_eq!(state(&a, &id), MessageState::Delivered);
    assert_eq!(rows_of(&b, 0, Folder::Inbox).len(), 1);
}

/// Undelivered, it outlives the history here; deleted there, it is still
/// acknowledged and never comes back.
#[test]
fn a_deleted_message_is_still_acknowledged() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let id = say(&mut a, "Hello");
    a.pass(70);
    let mail = a.out.iter().find(|p| kind(p) == "molt-dip-message-v1").expect("sent").envelopes[0].to_vec();
    b.hear(&mut a);
    b.pass(400);
    b.out.clear();
    let days = a.seat().compaction_windows().0;
    for d in [&mut a, &mut b] {
        d.d.now += (days + 1) * DAY;
        d.pass(400);
    }
    assert_eq!(state(&a, &id), MessageState::Sending);
    assert!(rows_of(&b, 0, Folder::Inbox).is_empty(), "over its time");
    b.out.clear();
    let to = peer(&mut b);
    b.seat().cmd_net_dip_mail(&to, &SecretBytes(mail), None).expect("ack");
    b.pass(400);
    assert!(rows_of(&b, 0, Folder::Inbox).is_empty());
    // whatever the partner's card is by now, the receipt was built
    assert!(b.out.iter().any(|p| kind(p) == "molt-dip-receipt-v1"), "{:?}", b.out.iter().map(kind).collect::<Vec<_>>());
    a.hear(&mut b);
    assert!(rows_of(&a, 0, Folder::Outbox).is_empty(), "delivered, it follows the history");
}

/// The connection is looked at again before every envelope, every attempt
/// and after a restart.
#[test]
fn a_separation_stops_a_message_under_way() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let id = say(&mut a, "Hello");
    a.pass(70);
    let sent = a.out.iter().find(|p| kind(p) == "molt-dip-message-v1").expect("sent");
    let (root, late) = (sent.root().to_string(), sent.envelopes[0].to_vec());
    let to = peer(&mut a);
    let due = |a: &mut Dao| a.seat().cmd_net_dip_due(&to, &root, None).is_ok();
    assert!(due(&mut a));
    a.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    assert!(!due(&mut a), "between two envelopes");
    a.out.clear();
    a.d.reopen();
    a.pass(120);
    assert!(!due(&mut a), "after a restart");
    a.pass(3 * 3_600);
    assert_eq!((messages(&a), state(&a, &id)), (0, MessageState::Cancelled));
    assert!(a.out.iter().any(|p| kind(p) == "molt-dip-separate-v1"), "the partner is told");
    b.hear(&mut a);
    assert_eq!(b.state(), ContactState::EndedByPartner);
    // what was under way comes after the end
    let from = peer(&mut b);
    b.seat().cmd_net_dip_mail(&from, &SecretBytes(late), None).expect("ack");
    b.pass(60);
    assert!(rows_of(&b, 0, Folder::Inbox).is_empty());
    let r = b.seat().cmd_diplomacy_message(from, Some(ExtText("Why?".into())), None, None);
    assert_eq!(refusal(r), DiplomacyRefusal::EndedByPartner);
    b.pass(120);
    a.hear(&mut b);
    a.out.clear();
    a.pass_by(DAY, 60, 1);
    assert!(a.out.is_empty(), "the notice was acknowledged");
    // nobody waits for it any more: it goes with the history
    a.d.now += (a.seat().compaction_windows().0 + 1) * DAY;
    a.pass(60);
    assert!(rows_of(&a, 0, Folder::Outbox).is_empty());
}

#[test]
fn both_sides_separate_at_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let id = say(&mut a, "Hello");
    talk(&mut a, &mut b, 3);
    assert_eq!(state(&a, &id), MessageState::Delivered);
    a.mode("off");
    for d in [&mut a, &mut b] {
        let to = peer(d);
        d.decide(json!({ "op": "separate", "peer": to, "history": "delete" }));
    }
    talk(&mut a, &mut b, 4);
    assert!(rows_of(&a, 0, Folder::Outbox).is_empty() && rows_of(&b, 0, Folder::Inbox).is_empty(), "deleted on both sides");
    settle(&mut a, &mut b);
    a.pass_by(DAY, 60, 1);
    b.pass_by(DAY, 60, 1);
    let kinds = |d: &Dao| d.out.iter().map(kind).collect::<Vec<_>>();
    assert_eq!((kinds(&a), kinds(&b)), (vec![], vec![]), "each knows, also with the switch off");
    let to = peer(&mut b);
    assert_eq!(refusal(b.seat().cmd_diplomacy_purge(to)), DiplomacyRefusal::Void(VoidReason::Deleted));
}

/// What was kept is for every member, also one whose store is new, and long
/// after the end.
#[test]
fn a_seat_that_catches_up_gets_the_kept_history() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "Hello");
    talk(&mut a, &mut b, 3);
    let to = peer(&mut b);
    let id = b.next();
    b.d.org(id, "set_chat_retention", "365");
    b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    b.pass(60);
    for wait in [0, 31 * DAY] {
        b.d.now += wait;
        b.pass(120);
        let held = rows_of(&b, 0, Folder::Inbox).len();
        std::fs::remove_dir_all(find(b.d.seats[2].1.path(), "diplomacy")).expect("lost");
        b.d.reopen();
        b.pass(300);
        assert_eq!((held, rows_of(&b, 2, Folder::Inbox).len()), (1, 1), "after {wait}");
    }
}

/// Deleting is for final blocks only.
#[test]
fn a_history_goes_once_its_vote_is_final() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "Hello");
    talk(&mut a, &mut b, 3);
    let to = peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    b.pass(60);
    assert_eq!(rows_of(&b, 0, Folder::Inbox).len(), 1, "kept");
    let id = b.apply(json!({ "op": "purge", "peer": to }));
    b.pass(900);
    assert_eq!(rows_of(&b, 0, Folder::Inbox).len(), 1, "not final");
    let waits = b.seat().effects_waiting();
    assert!(waits.iter().any(|w| w.effect == GatedEffect::DiplomacyErase && w.id == id.to_string()), "{waits:?}");
    b.d.all(crate::wallet_run::tests::finalize);
    b.pass(60);
    assert!((0..3).all(|s| rows_of(&b, s, Folder::Inbox).is_empty()));
}

#[test]
fn a_message_is_taken_back_until_it_is_delivered() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let (first, second) = (say(&mut a, "One"), put_up(&mut a, "Two", None));
    talk(&mut a, &mut b, 3);
    assert_eq!(refusal(a.seat().cmd_diplomacy_cancel(first)), DiplomacyRefusal::NoChange);
    let id = second["id"].as_str().expect("id").to_string();
    a.decide(second);
    let cancel = json!({ "op": "cancel", "id": id });
    a.seat().propose_payload(molt_core::Surface::Diplomacy, cancel.clone()).expect("put up");
    assert_eq!(state(&a, &id), MessageState::Signing, "decided, whatever is voted on it");
    a.decide(cancel);
    a.pass(3 * 3_600);
    assert_eq!((messages(&a), state(&a, &id)), (0, MessageState::Cancelled));
}

/// Members see that a message has its answer before they decide on another.
#[test]
fn a_second_reply_is_told_apart() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "One");
    talk(&mut a, &mut b, 2);
    let theirs = rows_of(&b, 0, Folder::Inbox).remove(0);
    assert!(!theirs.answered && !theirs.other_reply);
    let answered = |b: &mut Dao| rows_of(b, 0, Folder::Inbox).remove(0).answered && read(b, &theirs.id).answered;
    let other = |b: &mut Dao, id: &Value| {
        let row = read(b, id.as_str().expect("id"));
        assert!(!row.answered, "the partner's to answer");
        row.other_reply
    };
    let (first, second) = (put_up(&mut b, "Yes.", Some(&theirs.id)), put_up(&mut b, "No.", Some(&theirs.id)));
    let (one, two) = (first["id"].clone(), second["id"].clone());
    assert!(!answered(&mut b) && !other(&mut b, &one) && !other(&mut b, &two), "nothing is decided");
    b.decide(first);
    assert!(answered(&mut b) && !other(&mut b, &one) && other(&mut b, &two), "the open card warns");
    b.decide(second);
    assert!(answered(&mut b) && other(&mut b, &one) && other(&mut b, &two));
    b.decide(json!({ "op": "cancel", "id": one }));
    assert!(answered(&mut b) && other(&mut b, &one) && !other(&mut b, &two));
    b.decide(json!({ "op": "cancel", "id": two }));
    assert!(!answered(&mut b) && !other(&mut b, &one));
}

/// What was answered stays so when the connection ends.
#[test]
fn an_answer_outlives_the_connection() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "One");
    talk(&mut a, &mut b, 2);
    let theirs = rows_of(&b, 0, Folder::Inbox).remove(0).id;
    let reply = put_up(&mut b, "Yes.", Some(&theirs));
    b.decide(reply);
    talk(&mut a, &mut b, 3);
    let answered = |b: &mut Dao| rows_of(b, 0, Folder::Inbox).remove(0).answered && read(b, &theirs).answered;
    assert!(answered(&mut b));
    let to = peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    b.pass(60);
    assert!(answered(&mut b), "separated");
}

/// A row says that there is more to read.
#[test]
fn a_shortened_text_ends_in_an_ellipsis() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    for (text, cut) in [("x".repeat(120), false), ("y".repeat(121), true)] {
        let id = say(&mut a, &text);
        talk(&mut a, &mut b, 2);
        let ours = rows_of(&a, 0, Folder::Outbox).into_iter().find(|r| r.id == id).expect("sent").text.expect("text").0;
        let theirs = rows_of(&b, 0, Folder::Inbox).into_iter().find_map(|r| r.external?.text.filter(|t| t.0.starts_with(&text[..1])));
        assert_eq!(theirs.expect("text").0, ours);
        assert_eq!((ours.chars().count(), ours.ends_with('…'), ours == text), (120, cut, !cut));
    }
}

/// A pause holds messages up; switching off ends them.
#[test]
fn the_switch_holds_messages_up_or_ends_them() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.mode("paused");
    let id = {
        a.mode("on");
        let card = put_up(&mut a, "Hello", None);
        a.mode("paused");
        a.decide(card.clone());
        card["id"].as_str().expect("id").to_string()
    };
    a.pass(900);
    assert_eq!((messages(&a), state(&a, &id)), (0, MessageState::Held));
    a.mode("off");
    a.mode("on");
    a.pass(900);
    assert_eq!((messages(&a), state(&a, &id)), (0, MessageState::Cancelled));
}

#[test]
fn a_seat_approves_only_a_text_it_holds() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    let card = put_up(&mut a, "Hello", None);
    assert_eq!(a.d.seats[1].0.dip_text_missing(&card), None);
    let mut other = card.clone();
    other["version"] = json!("0".repeat(64));
    assert_eq!(a.seat().dip_text_missing(&other), Some(DiplomacyRefusal::NoContent));
    other = card;
    other["id"] = json!("0".repeat(64));
    assert_eq!(a.seat().dip_text_missing(&other), Some(DiplomacyRefusal::NoContent));
}

/// A partner has its share of a day; what is over it comes with a retry.
#[test]
fn a_partner_says_so_much_a_day() {
    use crate::ext_store::shelf::StoreRecord;
    use molt_core::ext_store::{DipRecord, Inbound};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "Hello");
    a.pass(70);
    let sent = a.out.iter().find(|p| kind(p) == "molt-dip-message-v1").expect("sent");
    let (mail, real) = (sent.envelopes[0].to_vec(), said(sent).remove(0));
    let since = b.d.now;
    b.seat().with_ext::<super::Diplomacy, _>(|_, o| {
        for i in 0..60 {
            let said = Said::Message { id: format!("{i:064x}"), reply_to: None, content: "0".repeat(64) };
            let s = Statement::new(real.from(), real.to(), real.conn(), said).expect("a message");
            let rec = DipRecord::Inbound(Inbound { stmt: hex::encode(s.to_bytes()), sig: "0".repeat(128), new_sig: None, text: None, json: None, files: Vec::new(), key: None });
            let id = StoreRecord::root(&rec);
            o.shelf.open_root(rec, "a", "", 3, true).expect("room");
            o.shelf.edit(&id, |l| (l.since, l.direct) = (since, true));
        }
    });
    let to = peer(&mut b);
    let hear = |b: &mut Dao| b.seat().cmd_net_dip_mail(&to, &SecretBytes(mail.clone()), None).expect("ack");
    let has = |b: &Dao| b.d.seats[0].0.dip.ext.open.as_ref().expect("open").shelf.index().inbound(&hash_of(&real.digest())).is_some();
    hear(&mut b);
    assert!(!has(&b), "over the day's share");
    b.d.now += DAY + 1;
    // the seat reads its clock on a beat
    b.pass(10);
    hear(&mut b);
    assert!(has(&b), "the next day");
}

/// Mail that fails its checks leaves no trace and gets no answer.
#[test]
fn an_invalid_message_is_silent() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "Hello");
    a.pass(70);
    let mail = a.out.iter().find(|p| kind(p) == "molt-dip-message-v1").expect("sent").envelopes[0].to_vec();
    let e = molt_daokey::seal::Envelope::decode(&mail).expect("an envelope");
    b.out.clear();
    let to = peer(&mut b);
    let other_text = molt_daokey::seal::Envelope { text: b"Bye".to_vec(), ..e.clone() };
    let mut signature = e.signature;
    signature[0] ^= 1;
    let other_sig = molt_daokey::seal::Envelope { signature, ..e };
    for bad in [other_text, other_sig] {
        let bad = bad.encode().expect("fits").to_vec();
        b.seat().cmd_net_dip_mail(&to, &SecretBytes(bad), None).expect("ack");
    }
    b.pass(900);
    assert!(rows_of(&b, 0, Folder::Inbox).is_empty() && b.out.is_empty());
}

#[test]
fn a_message_needs_a_partner_that_decided() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    let to = vote["peer"].as_str().expect("peer").to_string();
    let hi = || Some(ExtText("Hi".into()));
    assert_eq!(refusal(b.seat().cmd_diplomacy_message(to.clone(), hi(), None, None)), DiplomacyRefusal::Void(VoidReason::UnknownContact));
    b.decide(vote);
    b.pass(60);
    assert_eq!(refusal(b.seat().cmd_diplomacy_message(to.clone(), hi(), None, None)), DiplomacyRefusal::NotActive);
    b.seat().cmd_diplomacy_separate(to, History::Keep).expect("put up");
}

#[test]
fn a_receipt_names_what_it_acknowledges() {
    let (x, y, c) = ("01".repeat(32), "02".repeat(32), "03".repeat(32));
    let s = Statement::new(&x, Some(&y), Some(&c), Said::Separate).expect("a notice");
    let r = s.receipt().expect("a receipt");
    assert_eq!((r.from(), r.to(), r.conn()), (y.as_str(), Some(x.as_str()), Some(c.as_str())));
}

/// `partners` more with `each` messages, and as many deleted ones as are kept.
fn full_book(a: &mut Dao, partners: usize, each: usize) {
    use crate::ext_store::shelf::{StoreRecord, Tomb, TOMBS_MAX};
    use molt_core::diplomacy::{connection, Card};
    use molt_core::ext_store::{Arrival, DipMark, DipRecord, DipStatement, Inbound, Receipt, Sent, Side};
    let key = a.view().key.expect("a key");
    let hex_of = |kind: u8, i: usize| format!("{kind:02x}{i:062x}");
    let mut said = Vec::new();
    for i in 0..partners {
        let (pk, ours, theirs) = (hex_of(1, i), hex_of(2, i), hex_of(3, i));
        a.apply(json!({ "op": "contact", "peer": format!("{i:016x}"), "rev": 1, "pk": pk, "name": "P", "nonce": ours, "relays": ["ws://relay.example"] }));
        let card = Card {
            rev: 1, name: "P".into(), desc: String::new(), logo: None, inbox_epoch: 1, inbox_pk: hex_of(4, i),
            inbox_not_after: a.d.now + 30 * DAY, relays: vec!["ws://relay.example".into()],
        };
        let card = Statement::new(&pk, None, None, Said::Card(card)).expect("card");
        let conn = connection(&ours, &theirs);
        let confirm = |from: &str, to: &str, nonce: &str, other: &str| {
            let said = Said::Confirm { rev: 1, nonce: nonce.into(), peer_nonce: Some(other.into()), card: card.digest() };
            Statement::new(from, Some(to), Some(&conn), said).expect("confirm")
        };
        said.push((confirm(&key, &pk, &ours, &theirs), None));
        said.push((confirm(&pk, &key, &theirs, &ours), Some(None)));
        said.push((card.clone(), Some(None)));
        for m in 0..each {
            let text = ExtText(format!("message {m}"));
            let content = molt_core::ext_store::content_digest(Some(&text), None, &[]);
            let s = Said::Message { id: hex_of(5, i * 1_000 + m), reply_to: None, content };
            said.push((Statement::new(&pk, Some(&key), Some(&conn), s).expect("message"), Some(Some(text))));
        }
    }
    a.d.all(crate::wallet_run::tests::finalize);
    let now = a.d.now;
    let st = a.seat();
    let sig = "0".repeat(128);
    st.with_ext::<super::Diplomacy, _>(|_, o| {
        for i in 0..TOMBS_MAX {
            let conn = Some("01".repeat(32));
            let s = Said::Message { id: hex_of(6, i), reply_to: None, content: "0".repeat(64) };
            let s = Statement::new(&hex_of(1, 0), Some(&key), conn.as_deref(), s).expect("message");
            let rec = DipRecord::Inbound(Inbound { stmt: hex::encode(s.to_bytes()), sig: sig.clone(), new_sig: None, text: None, json: None, files: Vec::new(), key: None });
            let id = StoreRecord::root(&rec);
            o.shelf.open_root(rec, "b", "", 3, true).expect("room");
            let kind = super::book::End::Heard { peer: format!("{:016x}", i % partners), receipt: Some(sig.clone()) };
            let (owner, group) = ("a".to_string(), String::new());
            o.shelf.bury(&id, Tomb { id: hex::encode(id), owner, retry: hex_of(6, i), group, kind, closed_at: now, deleted_at: now });
        }
    });
    st.with_ext::<super::Diplomacy, _>(|_, o| {
        for (s, from) in said {
            let stmt = hex::encode(s.to_bytes());
            let Some(text) = from else {
                let rec = DipRecord::Statement(DipStatement { stmt, key: key.clone(), sig: sig.clone() });
                o.shelf.open_root(rec, "", "", 3, true).expect("room");
                continue;
            };
            let rec = DipRecord::Inbound(Inbound { stmt, sig: sig.clone(), new_sig: None, text, json: None, files: Vec::new(), key: None });
            let id = StoreRecord::root(&rec);
            // the seats take turns at listening
            let via = ["a", "b", "c"][usize::from(id[0]) % 3];
            if let Err(why) = o.shelf.open_root(rec, via, "", 3, true) {
                println!("full ({why}) at {} messages", o.shelf.index().all_messages().count());
                break;
            }
            o.shelf.edit(&id, |l| l.since = now);
            o.shelf.put(DipRecord::Arrival(Arrival { digest: s.digest(), via: "a".into(), at: now, invite: None, sig: sig.clone() }), true).expect("room");
            if s.receipt().is_some() {
                o.shelf.put(DipRecord::Receipt(Receipt { digest: s.digest(), side: Side::Ours, sig: sig.clone() }), true).expect("room");
                let sent = Some(Sent { k: 0, at: now });
                o.shelf.put(DipRecord::Mark(DipMark { root: hex::encode(id), by: "a".into(), n: 1, stored: true, sent, released: false, held_gen: 1, sig: sig.clone() }), true).expect("room");
            }
        }
    });
}

/// What a beat costs with a full book. Run it in release too.
#[test]
#[ignore = "a measurement"]
fn one_beat_with_thirty_partners_and_five_thousand_messages() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    full_book(&mut a, 29, 173);
    let now = a.d.now;
    let hex_of = |kind: u8, i: usize| format!("{kind:02x}{i:062x}");
    let st = a.seat();
    st.dip.post.out = None;
    let beats = 20;
    let (mut worst, start) = (std::time::Duration::ZERO, std::time::Instant::now());
    for i in 0..beats {
        let one = std::time::Instant::now();
        st.presence.clock_override = Some(now + i);
        st.dip_tick(now + i);
        st.dao_tick();
        st.ext_send(now + i);
        worst = worst.max(one.elapsed());
    }
    let all = start.elapsed();
    let held = st.dip.ext.open.as_ref().expect("open").shelf.index().all_messages().count();
    println!("index {:?}", st.dip.ext.open.as_ref().expect("open").shelf.total());
    println!("beat: mean {:?}, worst {worst:?}, {held} messages", all / u32::try_from(beats).expect("few"));
    let one = std::time::Instant::now();
    st.cmd_diplomacy_list(&listing(Folder::Inbox)).expect("a page");
    println!("a page of the inbox: {:?}", one.elapsed());
    let one = std::time::Instant::now();
    st.cmd_diplomacy_contacts().expect("a view");
    println!("the contacts: {:?}", one.elapsed());
    let per = |what: &str, n: u32, t: std::time::Instant| println!("{what}: {:?}", t.elapsed() / n);
    let o = st.dip.ext.open.as_ref().expect("open");
    let one = std::time::Instant::now();
    assert!((0..100).all(|_| st.dip_dues_len(o, now) < 100));
    per("what is due", 100, one);
    let one = std::time::Instant::now();
    assert!((0..100).all(|i| !o.shelf.tombs().any(|t| t.retry == hex_of(8, i))));
    per(&format!("a look through {} deleted ones", o.shelf.tombs().count()), 100, one);
    let one = std::time::Instant::now();
    for _ in 0..100 {
        assert!(st.cmd_net_dip_due("0000000000000001", "00", None).is_err());
    }
    per("asked before an envelope", 100, one);
}

/// Seat `i` wakes by `on`, with no rest.
pub(super) fn arm(d: &mut Dao, i: usize, on: &[&str]) {
    let s = &mut d.d.seats[i].0.session.settings;
    s.poke_wake_command = "true".to_string();
    (s.wake_min_interval_secs, s.wake_external_min_interval_secs) = (0, 0);
    s.wake_on = on.iter().map(|r| (*r).to_string()).collect();
}

/// The wakes of seat `i` since the last look.
pub(super) fn woke(d: &mut Dao, i: usize) -> Vec<String> {
    let st = &mut d.d.seats[i].0;
    for _ in 0..3 {
        crate::wake::await_idle(st);
        st.wake_tick();
    }
    crate::wake::await_idle(st);
    std::mem::take(&mut st.wake.log)
}

/// Asked for, a partner's message wakes a seat once, however often it comes.
/// The card its contact did not come by is no vote that waits.
#[test]
fn a_repeat_wakes_nobody() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    arm(&mut b, 0, &["vote_pending", "external"]);
    arm(&mut b, 1, &["vote_pending"]);
    for i in 0..2 {
        woke(&mut b, i);
    }
    let id = say(&mut a, "Hello");
    a.pass(70);
    let mail = a.out.iter().find(|p| kind(p) == "molt-dip-message-v1").expect("sent").envelopes[0].to_vec();
    b.hear(&mut a);
    assert_eq!((woke(&mut b, 0), woke(&mut b, 1)), (vec!["external".to_string()], vec![]));
    let row = rows_of(&b, 0, Folder::Inbox).remove(0).id;
    let news = |d: &mut Dao, i: usize| -> Vec<WakeAction> {
        let all = d.d.seats[i].0.read_actions();
        assert!(!all.iter().any(|a| matches!(a, WakeAction::Vote { external: true, .. })), "{all:?}");
        all.into_iter().filter(|a| matches!(a, WakeAction::Partner { .. })).collect()
    };
    assert!(b.d.seats[0].0.proposals.values().any(|p| p.payload["op"] == "contact" && p.state == molt_core::ProposalState::Proposed));
    assert!(matches!(&news(&mut b, 0)[..], [WakeAction::Partner { news: PartnerNews::Message, id, .. }] if *id == row));
    assert!(news(&mut b, 1).is_empty());
    let to = peer(&mut b);
    for _ in 0..3 {
        b.seat().cmd_net_dip_mail(&to, &SecretBytes(mail.clone()), None).expect("ack");
        b.pass(60);
    }
    assert!(woke(&mut b, 0).is_empty(), "a repeat");
    a.hear(&mut b);
    assert_eq!(state(&a, &id), MessageState::Delivered);
    // read, it waits no longer, also after a restart
    read(&mut b, &row);
    b.pass(60);
    assert!(woke(&mut b, 0).is_empty());
    let unread = |d: &Dao| d.d.seats.iter().map(|(st, _)| st.partner_news().len()).collect::<Vec<_>>();
    assert_eq!(unread(&b), [0, 1, 1], "read by one");
    b.d.reopen();
    b.pass(60);
    assert_eq!(unread(&b), [0, 1, 1]);
    assert_eq!(rows_of(&b, 0, Folder::Inbox).len(), 1);
}

#[test]
fn a_history_is_searched_sorted_and_opened_at_a_message() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    say(&mut a, "First offer");
    talk(&mut a, &mut b, 2);
    say(&mut b, "The answer");
    talk(&mut a, &mut b, 2);
    let list = |d: &mut Dao, q: super::Listing| match d.seat().cmd_diplomacy_list(&q).expect("a page") {
        Reply::DiplomacyList(v) => *v,
        other => panic!("{other:?}"),
    };
    let texts = |v: &molt_core::diplomacy::MessagesView| {
        let of = |r: &MessageView| r.external.as_ref().map_or(&r.text, |x| &x.text).as_ref().expect("text").0.clone();
        v.rows.iter().map(of).collect::<Vec<_>>()
    };
    assert!(matches!(a.seat().cmd_diplomacy_list(&listing(Folder::History)), Err(MoltError::Diplomacy(DiplomacyRefusal::Malformed(_)))));
    let with = Some(peer(&mut a));
    let q = || super::Listing { peer: with.clone(), ..listing(Folder::History) };
    assert_eq!(texts(&list(&mut a, q())), ["The answer", "First offer"]);
    assert_eq!(texts(&list(&mut a, super::Listing { oldest_first: true, ..q() })), ["First offer", "The answer"]);
    assert_eq!(texts(&list(&mut a, super::Listing { search: "OFFER".into(), ..q() })), ["First offer"]);
    let first = list(&mut a, q()).rows[1].id.clone();
    let v = list(&mut a, super::Listing { around: Some(first), page: 7, ..q() });
    assert_eq!((v.page, v.pages, v.total), (0, 1, 2));
}

/// Each contact's last message is the first row of its history.
fn last_fits(d: &Dao, seat: usize) -> Vec<Option<MessageView>> {
    let st = &d.d.seats[seat].0;
    let Ok(Reply::DiplomacyContacts(v)) = st.cmd_diplomacy_contacts() else { panic!("a view") };
    let of = |c: molt_core::diplomacy::ContactView| {
        let q = super::Listing { peer: Some(c.peer), ..listing(Folder::History) };
        let Ok(Reply::DiplomacyList(all)) = st.cmd_diplomacy_list(&q) else { panic!("a page") };
        let last = c.talk.expect("known").last;
        assert_eq!(last, all.rows.into_iter().next());
        last
    };
    v.contacts.into_iter().map(of).collect()
}

#[test]
fn a_contact_shows_its_last_message() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    assert_eq!(last_fits(&a, 0), [None]);
    put_up(&mut a, "a proposal", None);
    assert_eq!(last_fits(&a, 0), [None], "still voted on");
    let first = say(&mut a, "First offer");
    let of = |d: &Dao, i| last_fits(d, i).remove(0).expect("a message");
    assert_eq!((of(&a, 0).id, of(&a, 0).text), (first.clone(), Some(ExtText("First offer".into()))));
    talk(&mut a, &mut b, 3);
    assert_eq!((of(&a, 0).id, of(&a, 0).state), (first, MessageState::Delivered));
    say(&mut b, "The answer");
    talk(&mut a, &mut b, 2);
    for i in 0..3 {
        let last = of(&a, i);
        assert_eq!((last.state, last.text), (MessageState::Received, None));
        assert_eq!(last.external.and_then(|x| x.text), Some(ExtText("The answer".into())));
    }
    let unread = |a: &Dao, i: usize| match a.d.seats[i].0.cmd_diplomacy_contacts() {
        Ok(Reply::DiplomacyContacts(v)) => v.contacts[0].talk.as_ref().expect("known").unread,
        other => panic!("{other:?}"),
    };
    assert_eq!((unread(&a, 0), unread(&a, 1)), (1, 1));
    let answer = of(&a, 0).id;
    read(&mut a, &answer);
    assert_eq!((unread(&a, 0), unread(&a, 1)), (0, 1), "each seat its own");
    let gone = say(&mut a, "Never mind");
    let to = peer(&mut a);
    a.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    a.pass(60);
    assert_eq!((of(&a, 0).id, of(&a, 0).state), (gone, MessageState::Cancelled), "an ended one too");
}

/// Texts under one id, and one whose arrival no seat has said yet.
#[test]
fn the_last_message_is_one_that_counts() {
    use molt_core::diplomacy::connection;
    use molt_core::ext_store::{Arrival, DipRecord, Inbound};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    full_book(&mut a, 29, 2);
    let (key, now) = (a.view().key.expect("a key"), a.d.now);
    let hex_of = |kind: u8, i: usize| format!("{kind:02x}{i:062x}");
    let conn = connection(&hex_of(2, 0), &hex_of(3, 0));
    let mut put = |id: usize, text: &str, since: u64, at: Option<u64>| {
        let text = Some(ExtText(text.into()));
        let content = molt_core::ext_store::content_digest(text.as_ref(), None, &[]);
        let s = Said::Message { id: hex_of(9, id), reply_to: None, content };
        let s = Statement::new(&hex_of(1, 0), Some(&key), Some(&conn), s).expect("message");
        let rec = DipRecord::Inbound(Inbound { stmt: hex::encode(s.to_bytes()), sig: "0".repeat(128), new_sig: None, text, json: None, files: Vec::new(), key: None });
        let root = crate::ext_store::shelf::StoreRecord::root(&rec);
        a.seat().with_ext::<super::Diplomacy, _>(|_, o| {
            o.shelf.open_root(rec, "a", "", 3, true).expect("room");
            o.shelf.edit(&root, |l| l.since = since);
            if let Some(at) = at {
                let a = Arrival { digest: s.digest(), via: "a".into(), at, invite: None, sig: "0".repeat(128) };
                o.shelf.put(DipRecord::Arrival(a), true).expect("room");
            }
        });
        last_fits(&a, 0);
    };
    for n in 0..6 {
        put(1, &format!("one of six {n}"), now, Some(now + 10 + n));
    }
    put(2, "alone", now, Some(now + 5));
    put(3, "undated and old", now - 50, None);
    put(4, "undated and new", now + 90, None);
    put(5, "the same second", now, Some(now + 90));
    put(6, "the same second", now, Some(now + 90));
}

/// What is said of a vote with a partner may quote it: the row says so, and the
/// MCP log keeps no such body.
#[test]
fn the_discussion_of_a_message_is_marked() {
    use molt_core::{ChannelRef, ChatMessage, ProposalId, Surface};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    put_up(&mut a, "an offer", None);
    let st = &mut a.d.seats[0].0;
    let open = *st.proposals.iter().find(|(_, p)| p.payload["op"] == "message").expect("a card").0;
    let decided = st.chain.diplomacy.group.iter().find(|(_, p)| p["op"] == "contact").expect("a contact").0;
    for (n, channel) in [(1, ChannelRef::Group), (2, ChannelRef::Patch { id: ProposalId(open) }), (3, ChannelRef::Patch { id: ProposalId(decided) })] {
        st.chat.push(ChatMessage::text(molt_core::MessageId([n; 16]), "b", "words", crate::now_secs()).with_channel(channel));
    }
    let rows = st.applied_values(Surface::Chat, None, None);
    let marked: Vec<bool> = rows.iter().map(|(_, v)| v).filter(|v| v["body"] == "words").map(|v| v["external"] == true).collect();
    assert_eq!(marked, [false, true, true]);
}

/// Texts still voted on are passed over, not made into rows.
#[test]
fn many_proposals_make_no_rows() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let first = say(&mut a, "First offer");
    talk(&mut a, &mut b, 3);
    say(&mut b, "The answer");
    talk(&mut a, &mut b, 2);
    let second = say(&mut a, "Second offer");
    for n in 0..20 {
        put_up(&mut a, &format!("proposal {n}"), None);
    }
    super::message::ROWS.set(0);
    let Ok(Reply::DiplomacyContacts(v)) = a.seat().cmd_diplomacy_contacts() else { panic!("a view") };
    let last = v.contacts[0].talk.as_ref().and_then(|t| t.last.as_ref()).expect("a message");
    assert_eq!((&last.id, super::message::ROWS.get()), (&second, 2), "one of each side");

    // the newest goes: the one before stands
    let root = crate::ext_store::shelf::hash_of(&second);
    for d in 0..3 {
        a.d.seats[d].0.with_ext::<super::Diplomacy, _>(|_, o| o.shelf.discard(&root));
    }
    let left = last_fits(&a, 0).remove(0).expect("a message");
    assert!(left.id != second && left.id != first && left.state == MessageState::Received);

    // connected anew: each connection has its own
    let old = a.view().contacts.remove(0);
    a.decide(json!({ "op": "separate", "peer": old.peer, "history": "keep" }));
    a.pass(60);
    let pk = a.seat().dip_group().ended[0].contact.pk.clone();
    a.decide(json!({ "op": "contact", "peer": "ab".repeat(8), "rev": 1, "pk": pk, "name": "P", "nonce": "cd".repeat(32), "relays": ["ws://relay.example"] }));
    a.pass(60);
    let of: Vec<_> = last_fits(&a, 0).iter().map(|m| m.as_ref().map(|m| m.id.clone())).collect();
    assert_eq!(of.iter().flatten().collect::<Vec<_>>(), [&left.id]);
    assert_eq!(of.len(), 2);
}

/// Far more than a store takes, to see how the cost grows.
#[test]
#[ignore = "a measurement"]
fn the_contacts_of_a_hundred_partners() {
    let rt = runtime();
    let _guard = rt.enter();
    for (partners, each) in [(100, 10), (100, 100), (10, 1_000)] {
        let (mut a, _b) = connected();
        crate::ext_store::shelf::ROOMY.set(true);
        full_book(&mut a, partners, each);
        let st = a.seat();
        super::message::ROWS.set(0);
        let start = std::time::Instant::now();
        for _ in 0..10 {
            st.cmd_diplomacy_contacts().expect("a view");
        }
        let all = start.elapsed() / 10;
        let o = st.dip.ext.open.as_ref().expect("open");
        let start = std::time::Instant::now();
        let unread = (0..10).map(|_| super::news::unread(o).count()).max();
        println!("{partners} partners, {} messages: {all:?}, of it unread {:?} ({unread:?}), {} rows", o.shelf.index().all_messages().count(), start.elapsed() / 10, super::message::ROWS.get() / 10);
    }
    crate::ext_store::shelf::ROOMY.set(false);
}

#[test]
fn many_messages_cost_the_contacts_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    full_book(&mut a, 29, 100);
    let st = a.seat();
    super::message::ROWS.set(0);
    let Ok(Reply::DiplomacyContacts(v)) = st.cmd_diplomacy_contacts() else { panic!("a view") };
    assert_eq!((v.contacts.len(), super::message::ROWS.get()), (30, 29), "one row for each that has any");
    assert!(last_fits(&a, 0).iter().flatten().count() == 29);
}

/// The other seats wait for a first mark: three of them pass each own record
/// that waits, as in the Consulate's book.
#[test]
fn first_marks_go_before_own_records_but_not_all() {
    use molt_core::ext_store::{DipRecord, DipStatement, Sent};
    use molt_net::ext_frames::ExtFrame;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    a.pass(70);
    let (key, now) = (a.view().key.expect("a key"), a.d.now);
    let st = a.seat();
    let sig = "0".repeat(128);
    st.with_ext::<super::Diplomacy, _>(|st, o| {
        let mut roots = Vec::new();
        for i in 0..10_u8 {
            let said = Said::Message { id: format!("{i:064x}"), reply_to: None, content: "0".repeat(64) };
            let s = Statement::new(&key, Some(&"01".repeat(32)), Some(&"02".repeat(32)), said).expect("message");
            let rec = DipRecord::Statement(DipStatement { stmt: hex::encode(s.to_bytes()), key: key.clone(), sig: sig.clone() });
            let hash = o.shelf.name(&rec);
            roots.push(o.shelf.open_root(rec, "", "", 3, false).expect("room"));
            if i < 3 {
                o.broadcast(hash);
            }
        }
        for id in &roots[3..] {
            st.dip_mark(o, id, Some(Sent { k: 0, at: now }));
        }
        assert!(st.ext_write(o, now), "durable");
    });
    let mut order = String::new();
    for i in 1..=3 {
        // no beat: it would judge what this test made up
        st.ext_send(now + i);
        for f in st.dip.ext.sent.replace(Vec::new()).expect("a test wire") {
            if let Ok(ExtFrame::Part(p)) = ExtFrame::from_frame(&f) {
                order.push(if matches!(DipRecord::from_bytes(&p.bytes), Ok(DipRecord::Mark(_))) { 'm' } else { 'o' });
            }
        }
    }
    assert_eq!(order, "mmmommmomo");
}

/// Two of three seats start anew while the third is off, as in a rehearsal of
/// two DAOs. What was final here stays decided.
#[test]
fn a_restart_beside_an_absent_seat_keeps_the_connection() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let nonce = a.seat().dip_contacts()[0].1.nonce.clone();
    let restart = |a: &mut Dao| {
        a.d.away = vec![2];
        for i in [0, 1] {
            a.d.reopen_seat(i);
            let st = &mut a.d.seats[i].0;
            crate::wallet_run::tests::finalize(st);
            st.chain.peer_on_branch.remove("c");
            assert!(!st.is_final(st.chain.blocks.last().expect("tip").height));
        }
    };
    let hears = |a: &mut Dao| a.seat().dip_mailbox_of(&molt_core::ext_store::MemberSecret(nonce.clone())).is_some();
    restart(&mut a);
    let from = a.d.now;
    let after = (0..90).find(|_| {
        a.pass(10);
        hears(&mut a)
    });
    println!("listens again after {} s", a.d.now - from);
    assert_eq!(after, Some(0));
    assert_eq!(a.state(), ContactState::Active);
    let waits = a.seat().effects_waiting();
    assert!(waits.iter().all(|w| w.effect != GatedEffect::DiplomacySend), "{waits:?}");

    // not beside a fork, and not for another block of that number
    a.seat().chain.diverged.insert("c".into(), molt_core::ChainDivergence { peer: "c".into(), since_height: 1, seen_ts: 0 });
    a.pass(10);
    assert!(!hears(&mut a));
    a.seat().chain.diverged.clear();
    a.pass(10);
    assert!(hears(&mut a));

    // what waited takes its time along
    let card = put_up(&mut a, "Hello", None);
    let vote = a.apply(card);
    a.pass(500);
    restart(&mut a);
    a.pass(60);
    assert!(matches!(a.seat().dip_gate(vote), super::contact::Gate::Wait(_)));
    a.pass(120);
    assert_eq!(a.seat().dip_gate(vote), super::contact::Gate::Due);
}
