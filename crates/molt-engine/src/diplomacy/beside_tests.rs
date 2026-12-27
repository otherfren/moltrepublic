// SPDX-License-Identifier: GPL-3.0-or-later

//! What is known of a partner beside its statements, and records a seat on
//! v0.2.1 cannot read.

use molt_core::check::file_text_id;
use molt_core::diplomacy::{Folder, Said, Statement};
use molt_core::ext_store::{
    beside_root, sha256_hex, Book, DipRecord, ExtFile, ExtText, PartnerAbilities, PartnerLogo, EXT_FILES_CAP, LOGO_MIME, LOGO_NAME,
};
use molt_core::{Command, Reply};
use molt_storage::identity_sign;
use serde_json::{json, Value};

use super::book::{abilities, logos, Diplomacy, ABLE_AHEAD_SECS};
use super::contact_tests::Dao;
use super::drive_tests::runtime;
use super::review_tests::{hand, Ghost};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::{NotPut, Verdict};
use crate::{Caller, State};

/// Every seat of `a` says that it reads records with files, or says it no more.
pub(super) fn declare(a: &mut Dao, yes: bool) {
    let now = a.d.now;
    let caps: Vec<String> = yes.then(|| EXT_FILES_CAP.to_string()).into_iter().collect();
    let names: Vec<String> = a.seat().roster();
    a.d.all(|st| {
        let me = st.member();
        for (n, at) in names.iter().filter(|n| **n != me).zip(1..) {
            st.cmd_net_mirror_decl(n, true, 0, now + at, caps.clone(), 0, "").expect("heard");
        }
    });
}

/// Seat `hears` hears of each of the others whether it reads such records.
fn declare_to(a: &mut Dao, hears: usize, able: &[&str]) {
    let now = a.d.now;
    let names: Vec<String> = a.seat().roster();
    let st = &mut a.d.seats[hears].0;
    let me = st.member();
    for (n, at) in names.iter().filter(|n| **n != me).zip(1..) {
        let caps: Vec<String> = able.contains(&n.as_str()).then(|| EXT_FILES_CAP.to_string()).into_iter().collect();
        st.cmd_net_mirror_decl(n, true, 0, now + at, caps, 0, "").expect("heard");
    }
}

fn can(a: &Dao, seat: usize, p: &Ghost, card: u32, at: u64, names: &[&str]) -> DipRecord {
    let st = &a.d.seats[seat].0;
    let names = names.iter().map(|n| (*n).to_string()).collect();
    let mut r = PartnerAbilities { peer: p.peer.clone(), card, at: u32::try_from(at).expect("fits"), names, via: st.member(), sig: String::new() };
    r.sig = identity_sign(a.d.b.key(&st.member()), &r.signed_bytes(&st.republic_id()));
    DipRecord::Abilities(r)
}

fn image(a: &Dao, seat: usize, p: &Ghost, card: &Statement, sha256: &str) -> DipRecord {
    sized_image(a, seat, p, card, sha256, 900)
}

fn sized_image(a: &Dao, seat: usize, p: &Ghost, card: &Statement, sha256: &str, size: u64) -> DipRecord {
    let st = &a.d.seats[seat].0;
    let file = ExtFile { name: ExtText(LOGO_NAME.into()), mime: ExtText(LOGO_MIME.into()), size, sha256: sha256.into() };
    let mut r = PartnerLogo { peer: p.peer.clone(), card: card.digest(), file, via: st.member(), sig: String::new() };
    r.sig = identity_sign(a.d.b.key(&st.member()), &r.signed_bytes(&st.republic_id()));
    DipRecord::Logo(r)
}

/// The abilities of `peer` as seat `i` has them.
fn known(a: &Dao, i: usize, peer: &str) -> Option<(u32, u32, Vec<String>)> {
    let o = a.d.seats[i].0.dip.ext.open.as_ref().expect("open");
    abilities(o.shelf.root(&hash_of(&beside_root(peer)))?).map(|r| (r.card, r.at, r.names.clone()))
}

fn logo_of(a: &Dao, i: usize, peer: &str) -> Option<String> {
    let o = a.d.seats[i].0.dip.ext.open.as_ref().expect("open");
    logos(o.shelf.root(&hash_of(&beside_root(peer)))?).next().map(|r| r.file.sha256.clone())
}

/// The logo of `peer` as seat `st` shows it.
pub(super) fn shown(st: &State, peer: &str) -> Option<Vec<u8>> {
    let (at, f) = st.dip_logo_at(peer)?;
    super::beside::read_logo(&at, &f)
}

fn judge(st: &mut State, rec: &DipRecord) -> Verdict {
    let now = st.presence_now();
    let mut o = st.dip.ext.open.take().expect("open");
    let said = <Diplomacy as crate::ext_store::Rules>::place(st, &mut o, rec, now, false);
    st.dip.ext.open = Some(o);
    said
}

#[test]
fn a_partner_says_itself_which_of_its_abilities_are_newest() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let now = a.d.now;
    let first = can(&a, 0, &p, 1, now, &[EXT_FILES_CAP]);
    assert_eq!(a.seat().ext_put::<Diplomacy>(vec![first.clone()]), Err(NotPut::FilesUnready), "a seat could not read it");
    declare(&mut a, true);
    a.seat().ext_put::<Diplomacy>(vec![first]).expect("taken");
    a.pass(30);
    let full = (1, u32::try_from(now).expect("fits"), vec![EXT_FILES_CAP.to_string()]);
    assert_eq!((0..3).map(|i| known(&a, i, &p.peer)).collect::<Vec<_>>(), vec![Some(full.clone()); 3], "one record, all seats");

    // whatever comes later but is older changes nothing
    let me = a.d.seats[1].0.member();
    let older = can(&a, 1, &p, 1, now - 1, &[]);
    hand(a.seat(), &me, &older);
    assert_eq!(known(&a, 0, &p.peer), Some(full.clone()));
    // a card nobody has, and a clock far ahead
    let next = can(&a, 1, &p, 2, now, &[]);
    assert_eq!(judge(a.seat(), &next), Verdict::Wait);
    let clock = a.seat().presence_now();
    let ahead = can(&a, 1, &p, 1, clock + ABLE_AHEAD_SECS + 1, &[]);
    assert_eq!(judge(a.seat(), &ahead), Verdict::No("time"));
    hand(a.seat(), &me, &ahead);
    assert_eq!(known(&a, 0, &p.peer), Some(full));
    // what it says next gets through
    let newer = can(&a, 1, &p, 1, now + 1, &[]);
    hand(a.seat(), &me, &newer);
    assert_eq!(known(&a, 0, &p.peer).map(|k| k.2), Some(Vec::new()));

    a.decide(json!({ "op": "separate", "peer": p.peer, "history": "keep" }));
    a.pass(300);
    assert_eq!((0..3).filter_map(|i| known(&a, i, &p.peer)).count(), 0, "it goes with the contact");
    assert_eq!(judge(a.seat(), &newer), Verdict::Wait, "and nobody brings it back");
}

#[test]
fn a_logo_stands_as_long_as_the_newest_card_names_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let (one, two) = (sha256_hex(b"one"), sha256_hex(b"two"));
    let with = |rev: u32, logo: Option<&String>, till: u64| {
        let s = p.card(rev, "P", till);
        let Said::Card(mut c) = s.said().clone() else { panic!("no card") };
        c.logo = logo.cloned();
        Statement::new(&p.pk, None, None, Said::Card(c)).expect("card")
    };
    let till = a.d.now + 300 * 86_400;
    let (c2, c3) = (with(2, Some(&one), till), with(3, Some(&two), till));
    let (l1, l2) = (image(&a, 1, &p, &c2, &one), image(&a, 1, &p, &c3, &two));
    assert_eq!(judge(a.seat(), &l1), Verdict::Wait, "no card names it");
    for (card, rec, sha) in [(&c2, &l1, &one), (&c3, &l2, &two)] {
        p.mail(a.seat(), card, None);
        a.pass(60);
        assert_eq!(logo_of(&a, 0, &p.peer), None, "the one before went with its card");
        assert_eq!(judge(a.seat(), rec), Verdict::Took);
        assert_eq!(logo_of(&a, 0, &p.peer).as_ref(), Some(sha));
    }
    assert_eq!(judge(a.seat(), &l1), Verdict::Wait);
    let o = a.seat().dip.ext.open.as_mut().expect("open");
    assert_eq!(o.shelf.root(&hash_of(&beside_root(&p.peer))).map(|e| e.group.clone()), Some(p.peer.clone()), "it takes the partner's room");
}

/// v0.2.1 starts an empty store at the first record it cannot read, and removes
/// every record its index does not name. What it cannot read outlives both.
#[test]
fn an_older_build_costs_the_store_nothing() {
    use molt_core::diplomacy::Folder;
    use molt_core::ext_store::FileState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    b.pass(60);
    let peer = super::message_tests::peer(&mut b);
    let st = b.seat();
    let read = |st: &mut State| {
        let o = st.dip.ext.open.as_ref().expect("open");
        let room = o.files.as_ref().expect("files").taken().0;
        let lives: Vec<_> = o.shelf.roots().map(|(id, e)| (*id, serde_json::to_string(&e.life).expect("json"))).collect();
        (o.shelf.rows(), o.shelf.recount(), room, lives, o.shelf.has_files(), st.dip_takes_files(o, &st.dip_group().contacts[0].1.clone(), st.presence_now()))
    };
    let was = read(st);
    assert!(was.2 > 500_000 && was.5);

    let handle = st.active.as_ref().expect("open").handle.clone();
    let l = handle.load_ext_blocking(Book::Diplomacy).expect("read");
    let (index, later) = (l.index.expect("written"), l.later[0].clone());
    let body: Value = serde_json::from_slice(&index.body).expect("json");
    let names = |b: &Value| b["roots"].as_array().expect("roots").iter().map(|r| r["id"].as_str().expect("id").to_string()).collect::<Vec<_>>();
    let apart = names(&serde_json::from_slice(&later.body).expect("json"));
    assert!(apart.len() == 2 && apart.contains(&beside_root(&peer)), "the letter, and what goes beside: {apart:?}");
    assert!(!names(&body).is_empty() && names(&body).iter().all(|n| !apart.contains(n)));
    assert_eq!(body.as_object().expect("an object").len(), 4, "nothing v0.2.1 does not know: {:?}", body.as_object().map(|o| o.keys().collect::<Vec<_>>()));

    // it changes something and writes
    let mut other = body.clone();
    other["meta"]["gen"] = json!(body["meta"]["gen"].as_u64().expect("a number") + 1_000);
    let records = index.records.clone();
    let index = molt_storage::ext_files::ExtIndex { body: serde_json::to_vec(&other).expect("json"), records };
    st.dip.ext.open = None;
    handle.__apply_ext_as_v021(Book::Diplomacy, index).expect("written");
    // from its own disk, before any other seat has said a word
    let clock = b.d.now + 1;
    let st = b.seat();
    crate::chain::membership_tests::heard(st, "b", clock, clock);
    st.dip_tick(clock);
    assert_eq!(st.dip.ext.open.as_ref().expect("open").shelf.rows(), was.0);
    b.pass(130);
    let now = read(b.seat());
    assert_eq!((&now.0, &now.1), (&was.0, &was.1), "every record, once");
    assert_eq!((now.2, now.3, now.4, now.5), (was.2, was.3, was.4, was.5));
    let files = super::message_tests::rows_of(&b, 0, Folder::Inbox).remove(0).files;
    assert!(files.iter().all(|f| f.state == FileState::Here), "{files:?}");
}

/// v0.2.1 would sign our message with files without their key, for it knows the
/// field: it never gets to see it, and the next build signs and sends it.
#[test]
fn an_older_build_never_sees_our_message_with_files() {
    use molt_core::diplomacy::{Folder, MessageState};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let card = put_up(&mut a, &some_files());
    a.decide(card.clone());
    let id = hash_of(card["id"].as_str().expect("id"));
    for i in 0..3 {
        let st = &mut a.d.seats[i].0;
        assert!(st.dip.ext.open.as_ref().expect("open").shelf.index().own_message(&hex::encode(id)).is_none(), "not signed yet");
        let handle = st.active.as_ref().expect("open").handle.clone();
        let l = handle.load_ext_blocking(Book::Diplomacy).expect("read");
        let index = l.index.expect("written");
        let mut body: Value = serde_json::from_slice(&index.body).expect("json");
        assert!(body["roots"].as_array().expect("roots").iter().all(|r| r["id"] != json!(hex::encode(id))), "it would sign it");
        body["meta"]["gen"] = json!(body["meta"]["gen"].as_u64().expect("a number") + 1_000);
        let index = molt_storage::ext_files::ExtIndex { body: serde_json::to_vec(&body).expect("json"), records: index.records };
        st.dip.ext.open = None;
        handle.__apply_ext_as_v021(Book::Diplomacy, index).expect("written");
    }
    a.pass(130);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    // the receipt takes two seats that have them
    b.pass(200);
    assert!(files_whole(&b).iter().filter(|n| **n == 2).count() >= 2);
    a.hear(&mut b);
    assert_eq!(super::message_tests::rows_of(&a, 0, Folder::Outbox).remove(0).state, MessageState::Delivered);
}

/// Whether each list the first seat sends names `root`.
fn named(a: &mut Dao, root: &[u8; 32], hours: u64) -> Vec<bool> {
    a.d.all(|st| drop(st.dip.ext.sent.replace(Vec::new())));
    let mut n = Vec::new();
    for _ in 0..hours * 4 {
        a.d.now += 900;
        let now = a.d.now;
        let other = a.d.seats[1].0.member();
        let st = a.seat();
        crate::chain::membership_tests::heard(st, &other, now, now);
        st.dip_tick(now);
        (0..8).for_each(|_| st.ext_send(now));
        for f in st.dip.ext.sent.replace(Vec::new()).unwrap_or_default() {
            if let Ok(molt_net::ext_frames::ExtFrame::Summary(page)) = molt_net::ext_frames::ExtFrame::from_frame(&f) {
                n.push(page.rows.iter().any(|(id, _)| id == root));
            }
        }
    }
    n
}

/// One of `a` with files that the partner has: its card, and the roots of the
/// statement and the receipt.
fn delivered(a: &mut Dao, b: &mut Dao) -> (Value, [[u8; 32]; 2]) {
    let (card, roots) = sent(a);
    b.hear(a);
    b.hear_aside(a);
    lend(b, &some_files());
    b.pass(200);
    a.hear(b);
    let id = card["id"].as_str().expect("id").to_string();
    assert_eq!(super::message_tests::state(a, &id), molt_core::diplomacy::MessageState::Delivered);
    (card, roots)
}

fn sent(a: &mut Dao) -> (Value, [[u8; 32]; 2]) {
    let card = put_up(a, &some_files());
    a.decide(card.clone());
    a.pass(120);
    let id = card["id"].as_str().expect("id");
    let ix = a.seat().dip.ext.open.as_ref().expect("open").shelf.index();
    let root = *ix.own_message(id).expect("signed");
    let receipt = hash_of(&ix.own(&root).expect("signed").digest);
    (card, [root, receipt])
}

/// The part of seat `i`'s store that v0.2.1 reads.
fn main_part(a: &Dao, i: usize) -> (molt_storage::ext_files::ExtIndex, Value) {
    let handle = &a.d.seats[i].0.active.as_ref().expect("open").handle;
    let index = handle.load_ext_blocking(Book::Diplomacy).expect("read").index.expect("written");
    let body = serde_json::from_slice(&index.body).expect("json");
    (index, body)
}

fn at_root<'a>(body: &'a Value, root: &[u8; 32]) -> Option<&'a Value> {
    body["roots"].as_array().expect("roots").iter().find(|r| r["id"] == json!(hex::encode(root)))
}

/// Seat `i` was on v0.2.1, which left its part of the store like this.
fn left_by_v021(a: &mut Dao, i: usize, index: molt_storage::ext_files::ExtIndex, body: &Value) {
    let st = &mut a.d.seats[i].0;
    st.dip.ext.open = None;
    let index = molt_storage::ext_files::ExtIndex { body: serde_json::to_vec(body).expect("json"), records: index.records };
    st.active.as_ref().expect("open").handle.__apply_ext_as_v021(Book::Diplomacy, index).expect("written");
}

/// So many newer decisions that the chain names the ones before no more.
fn forget_messages(a: &mut Dao, card: &Value) {
    for i in 0..molt_core::diplomacy::MESSAGES_KEPT {
        let mut c = card.clone();
        c["id"] = json!(format!("{i:064x}"));
        a.apply(c);
    }
    a.d.all(crate::wallet_run::tests::finalize);
    let id = card["id"].as_str().expect("id");
    assert!(a.seat().dip_group().message(id).is_none(), "forgotten");
}

/// v0.2.1 deletes a statement whose message neither the chain names nor its
/// store holds, and the receipt with it.
#[test]
fn a_delivered_message_outlives_a_time_on_the_older_build() {
    use molt_core::diplomacy::{Folder, MessageState};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let (card, roots) = delivered(&mut a, &mut b);
    let id = card["id"].as_str().expect("id").to_string();
    a.pass(30);
    let parts: Vec<_> = (0..3).map(|i| main_part(&a, i)).collect();
    for (_, body) in &parts {
        assert!(at_root(body, &hash_of(&id)).is_none());
        // else that build counts it among those the partner lacks
        assert!(roots.iter().all(|r| at_root(body, r).is_some()));
    }
    a.d.all(|st| st.dip.ext.open = None);
    forget_messages(&mut a, &card);
    for (i, (index, mut body)) in parts.into_iter().enumerate() {
        body["roots"].as_array_mut().expect("roots").retain(|r| roots.iter().all(|id| r["id"] != json!(hex::encode(id))));
        left_by_v021(&mut a, i, index, &body);
    }
    a.pass(60);
    let shown = |a: &Dao, i: usize| super::message_tests::rows_of(a, i, Folder::Outbox).into_iter().find(|r| r.id == id).map(|r| r.state);
    assert_eq!((0..3).map(|i| shown(&a, i)).collect::<Vec<_>>(), vec![Some(MessageState::Delivered); 3]);
    a.pass_by(3 * 86_400, 3_600, 2);
    assert_eq!((0..3).map(|i| shown(&a, i)).collect::<Vec<_>>(), vec![Some(MessageState::Delivered); 3]);
    assert_eq!(files_whole(&a), [2, 2, 2]);
}

/// The partner's receipt came while the seat was on v0.2.1.
#[test]
fn a_receipt_the_older_build_took_counts() {
    use molt_core::diplomacy::MessageState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let (card, [_, receipt]) = sent(&mut a);
    a.pass(30);
    let (index, mut body) = main_part(&a, 0);
    a.d.seats[0].0.dip.ext.open = None;
    a.d.away = vec![0];
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &some_files());
    b.pass(200);
    for p in std::mem::take(&mut b.out) {
        let st = &mut a.d.seats[1].0;
        let Some(mailbox) = st.dip_mailbox_of(&p.nonce) else { continue };
        for e in &p.envelopes {
            st.cmd_net_dip_mail(&mailbox, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("stored");
        }
    }
    a.pass(60);
    let (_, theirs) = main_part(&a, 1);
    let with = at_root(&theirs, &receipt).expect("taken").clone();
    body["roots"].as_array_mut().expect("roots").push(with);
    left_by_v021(&mut a, 0, index, &body);
    a.d.away = vec![1, 2];
    a.pass(30);
    assert_eq!(super::message_tests::state(&a, card["id"].as_str().expect("id")), MessageState::Delivered);
}

/// A seat may get the statement and the receipt before the content.
#[test]
fn the_copies_follow_the_content_in_whatever_order_it_comes() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let (card, roots) = delivered(&mut a, &mut b);
    let content = hash_of(card["id"].as_str().expect("id"));
    let copied = |a: &Dao| {
        let l = a.d.seats[2].0.active.as_ref().expect("open").handle.load_ext_blocking(Book::Diplomacy).expect("read");
        let later: Vec<Value> = l.later.iter().map(|i| serde_json::from_slice(&i.body).expect("json")).collect();
        let main = main_part(a, 2).1;
        assert!(roots.iter().all(|r| at_root(&main, r).is_some()));
        [content, roots[0], roots[1]].map(|r| later.iter().any(|body| at_root(body, &r).is_some()))
    };
    assert_eq!(copied(&a), [true; 3]);
    a.d.away = vec![0, 1];
    a.d.seats[2].0.dip.ext.open.as_mut().expect("open").shelf.discard(&content);
    a.pass(30);
    assert_eq!(copied(&a), [false; 3]);
    a.d.away.clear();
    a.pass(900);
    assert_eq!(copied(&a), [true; 3]);
}

/// A seat on v0.2.1 would drop the statement and be offered it again.
#[test]
fn the_statement_of_a_forgotten_message_is_not_offered_to_an_older_seat() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let (card, roots) = delivered(&mut a, &mut b);
    declare(&mut a, false);
    assert!(roots.iter().all(|r| named(&mut a, r, 30).iter().all(|n| *n)), "the chain names it");
    forget_messages(&mut a, &card);
    for root in &roots {
        let n = named(&mut a, root, 48);
        let full = n.iter().filter(|n| **n).count();
        assert!(n.len() > 100 && full <= 3, "{full} of {}", n.len());
    }
}

/// A seat that never reads them asks for all a list names.
#[test]
fn old_records_are_named_once_a_day_while_a_seat_cannot_read_them() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let rec = can(&a, 0, &p, 1, a.d.now, &[]);
    a.seat().ext_put::<Diplomacy>(vec![rec]).expect("taken");
    a.pass(60);
    let root = hash_of(&beside_root(&p.peer));
    assert!(named(&mut a, &root, 30).iter().all(|n| *n), "every seat reads them");
    declare(&mut a, false);
    let n = named(&mut a, &root, 48);
    let full = n.iter().filter(|n| **n).count();
    assert!(n.len() > 100 && (1..=3).contains(&full), "{full} of {}", n.len());
}

/// Two DAOs that told each other that their builds take files.
fn with_files() -> (Dao, Dao) {
    let (mut a, mut b) = super::contact_tests::connected();
    declare(&mut a, true);
    declare(&mut b, true);
    for _ in 0..3 {
        a.pass(20);
        b.pass(20);
        b.hear_aside(&mut a);
        a.hear_aside(&mut b);
    }
    (a, b)
}

/// Every seat of `d` gets the files among `all` that it misses, as from another
/// seat.
fn lend(d: &mut Dao, all: &[Vec<u8>]) {
    for (st, _) in &mut d.d.seats {
        let o = st.dip.ext.open.as_mut().expect("open");
        let book = o.files.as_mut().expect("files");
        for w in book.wanted() {
            let Some(b) = all.iter().find(|b| u64::try_from(b.len()) == Ok(w.id.size) && sha256_hex(b) == w.id.sha256) else { continue };
            let mut part = book.blobs.resume(&w.name, &w.id.sha256, w.id.size).expect("nobody writes it");
            for (i, piece) in (0..).zip(b.chunks(44_000)) {
                part.put(i, piece).expect("put");
            }
            part.finish().expect("whole");
            let roots = book.landed(&w.id, 1, true, 0);
            o.touched.extend(roots);
        }
    }
    d.pass(30);
}

/// The steps of a member's file, as its task asks for them.
fn attach(st: &mut State, ticket: u64, blob: molt_storage::ext_blobs::StagedBlob) {
    use crate::consulate::files::{Beside, Slot};
    let slot = Slot::default();
    slot.put(Beside::Whole(blob));
    st.beside = Some(slot.clone());
    st.cmd_net_external_file(Book::Diplomacy, ticket, false).expect("a place");
    let Some(Beside::Place(blob, scope)) = slot.take() else { panic!("no place") };
    blob.keep(&scope).expect("kept");
    st.cmd_net_external_file(Book::Diplomacy, ticket, true).expect("in");
}

/// The card for a message with these files, all here at each seat of `a`.
fn put_up(a: &mut Dao, all: &[Vec<u8>]) -> Value {
    let to = super::message_tests::peer(a);
    let mut files = Vec::new();
    for (i, b) in all.iter().enumerate() {
        let size = u64::try_from(b.len()).expect("fits");
        let (ticket, blobs) = a.seat().ext_file_begin::<Diplomacy>(&to, true, size).expect("room");
        let mut w = blobs.stage(size).expect("stage");
        w.push(b).expect("push");
        attach(a.seat(), ticket, w.finish().expect("whole"));
        let mime = if size < 10 { "text/plain" } else { "application/octet-stream" };
        files.push(ExtFile { name: ExtText(format!("{i}.bin")), mime: ExtText(mime.into()), size, sha256: sha256_hex(b) });
    }
    a.seat().dip_message_with(to, Some(ExtText("see".into())), None, files, None).expect("put up");
    let card = a.seat().proposals.values().find(|p| p.payload["op"] == "message").expect("a card").payload.clone();
    a.pass(10);
    lend(a, all);
    card
}

/// Decided by `a`: a message with these files.
fn send_files(a: &mut Dao, all: &[Vec<u8>]) -> String {
    let card = put_up(a, all);
    a.decide(card.clone());
    a.pass(120);
    card["id"].as_str().expect("id").to_string()
}

fn some_files() -> Vec<Vec<u8>> {
    let long = (0..500_000u32).map(|i| i.to_le_bytes()[usize::from(i % 7 == 0)]).collect();
    vec![long, b"short".to_vec()]
}

/// The first of these: pieces of a file.
fn is_pieces(p: &super::post::Parcel) -> bool {
    use molt_daokey::seal::Enclosure;
    p.envelopes.first().is_some_and(|e| matches!(Enclosure::decode(e), Ok(Enclosure::Pieces { .. })))
}

fn files_whole(d: &Dao) -> Vec<usize> {
    let of = |st: &State| st.dip.ext.open.as_ref().map_or(0, |o| crate::ext_store::files::whole_files(o));
    d.d.seats.iter().map(|(st, _)| of(st)).collect()
}

#[test]
fn a_message_with_files_is_acknowledged_by_who_holds_them() {
    use molt_core::diplomacy::MessageState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    let id = send_files(&mut a, &all);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Sending);
    b.hear(&mut a);
    let row = |d: &Dao| super::message_tests::rows_of(d, 0, Folder::Inbox).remove(0);
    let sizes: Vec<u64> = row(&b).files.iter().map(|f| f.size).collect();
    assert_eq!(sizes, [500_000, 5], "the letter is ahead of its files");
    b.pass(200);
    a.hear(&mut b);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Sending, "nobody signs for files it lacks");

    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).map(|p| p.envelopes.len()).collect::<Vec<_>>(), [3], "twelve pieces and one, seven at most in each");
    b.hear_aside(&mut a);
    let here = files_whole(&b);
    assert_eq!(here.iter().filter(|n| **n == 2).count(), 2, "at both listening seats: {here:?}");
    lend(&mut b, &all);
    b.pass(200);
    a.hear(&mut b);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Delivered);
    let files = row(&b).files;
    assert!(files.iter().all(|f| f.state == molt_core::ext_store::FileState::Here), "{files:?}");
}

#[test]
fn a_partner_is_asked_for_what_stays_away_and_sends_only_that() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    // the first enclosure comes, the others are lost
    let mut load = a.aside.remove(a.aside.iter().position(is_pieces).expect("sent"));
    load.envelopes.truncate(1);
    a.aside.clear();
    b.take_aside(&load);
    b.pass(300);
    assert!(!b.aside.iter().any(is_want), "not at once");
    b.pass(700);
    let asked = b.aside.iter().filter(|p| is_want(p)).count();
    assert!((1..=2).contains(&asked), "each listening seat for itself: {asked}");
    a.hear_aside(&mut b);
    let again: Vec<_> = a.aside.iter().filter(|p| is_pieces(p)).collect();
    assert_eq!(again.len(), 1, "one seat answers");
    assert_eq!(again[0].envelopes.len(), 2, "five pieces and one");
    // asked again and again it gives no more than so much a day
    let want = b_want(&b, &a);
    for _ in 0..40 {
        a.pass(600);
        a.take_aside(&want);
    }
    let sent = a.aside.iter().filter(|p| is_pieces(p)).count();
    assert!((3..=12).contains(&sent), "{sent}");
    b.hear_aside(&mut a);
    assert_eq!(files_whole(&b).iter().filter(|n| **n == 2).count(), 2);
}

fn is_want(p: &super::post::Parcel) -> bool {
    use molt_daokey::seal::Enclosure;
    p.envelopes.first().is_some_and(|e| matches!(Enclosure::decode(e), Ok(Enclosure::Want { .. })))
}

/// A question of `b` for the whole first file.
fn b_want(b: &Dao, a: &Dao) -> super::post::Parcel {
    use molt_daokey::seal::{Enclosure, Range};
    let o = b.d.seats[0].0.dip.ext.open.as_ref().expect("open");
    let root = *o.files.as_ref().expect("files").awaited().iter().next().expect("awaited");
    let like = a.d.seats[0].0.dip.ext.open.as_ref().expect("open");
    let nonce = a.d.seats[0].0.dip_mailboxes(like, a.d.now).into_values().next().expect("a mailbox").nonce;
    let e = Enclosure::Want { message: root, ranges: vec![Range { file: 0, first: 0, end: 12 }] };
    super::post::Parcel {
        peer: String::new(), relays: Vec::new(), nonce, inbox: molt_daokey::seal::InboxPublic::new(1, [4; 32]).expect("a key"),
        envelopes: vec![e.encode().expect("fits")], root: String::new(), k: 0,
    }
}

#[test]
fn a_partner_whose_build_takes_no_files_is_sent_none() {
    use molt_core::diplomacy::DiplomacyRefusal;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = super::contact_tests::connected();
    declare(&mut a, true);
    let try_it = |a: &mut Dao| {
        let to = super::message_tests::peer(a);
        let file = ExtFile { name: ExtText("a".into()), mime: ExtText("b/c".into()), size: 5, sha256: sha256_hex(b"short") };
        super::contact_tests::refusal(a.seat().dip_message_with(to, None, None, vec![file], None))
    };
    a.pass(20);
    b.pass(20);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::PartnerTakesNoFiles, "it said nothing");
    a.hear_aside(&mut b);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::PartnerTakesNoFiles, "it said no");
    declare(&mut b, true);
    b.pass(20);
    a.hear_aside(&mut b);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::FileMissing, "now only the file is missing");
    // what it said is old
    a.pass_by(31 * 86_400, 86_400, 2);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::PartnerTakesNoFiles);
}

fn picture(edge: u32, format: image::ImageFormat) -> Vec<u8> {
    crate::image_fit::tests::noisy(edge, edge, format)
}

/// The DAO decides on this image.
fn vote_image(a: &mut Dao, bytes: &[u8]) {
    use base64::Engine as _;
    let id = a.next();
    let change = molt_core::ChainChange::Applied {
        proposal_id: id, surface: molt_core::Surface::Organization,
        payload: json!({ "op": "set_image", "value": "x.png", "bytes_b64": base64::engine::general_purpose::STANDARD.encode(bytes) }),
    };
    let signers = a.d.signers();
    let block = a.d.b.commit(change, &signers);
    a.d.all(|st| st.receive_block(block.clone()));
    a.d.all(crate::wallet_run::tests::finalize);
}

#[test]
fn a_logo_goes_with_the_card_and_comes_in_checked() {
    use super::logo_check::is_logo;
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    assert!(is_logo(&good) && is_logo(&picture(64, image::ImageFormat::Jpeg)));
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec();
    let wide = picture(300, image::ImageFormat::Png);
    assert!(wide.len() > 200_000);
    // few bytes that open to many
    let bomb = {
        let mut out = std::io::Cursor::new(Vec::new());
        image::GrayImage::new(6_000, 6_000).write_to(&mut out, image::ImageFormat::Png).expect("encodes");
        out.into_inner()
    };
    assert!(bomb.len() < 200_000);
    for bad in [&svg, &wide, &bomb, &good[..good.len() / 2].to_vec(), &Vec::new()] {
        assert!(!is_logo(bad), "{} bytes", bad.len());
    }

    let (mut a, mut b) = with_files();
    assert!(b.view().contacts[0].takes_files);
    let show = |a: &mut Dao, bytes: &[u8]| {
        vote_image(a, bytes);
        a.pass(600);
    };
    show(&mut a, &wide);
    let say = |a: &mut Dao, desc: &str, logo: Option<bool>| {
        a.seat().cmd_diplomacy_profile("Ada".into(), desc.into(), logo).map(|_| {
            let put = a.seat().proposals.values().filter(|p| p.payload["op"] == "profile").max_by_key(|p| p.payload["rev"].as_u64()).expect("a card").payload.clone();
            a.decide(put.clone());
            put["logo"].clone()
        })
    };
    let logo = |a: &mut Dao| {
        let v = a.view();
        (v.logo, v.logo_unfit)
    };
    assert_eq!(logo(&mut a), (false, false), "nobody asked for it");
    assert_eq!(say(&mut a, "", Some(true)).expect("put up"), json!(true));
    assert_eq!(say(&mut a, "bakes", None).expect("put up"), json!(true), "left as it is");
    assert!(say(&mut a, "bakes", Some(true)).is_err(), "no change");
    a.pass(600);
    assert_eq!(a.seat().dip_logo_hash(), None);
    assert_eq!(logo(&mut a), (true, true));
    show(&mut a, &good);
    assert_eq!(a.seat().dip_logo_hash(), Some(sha256_hex(&good)));
    assert_eq!(logo(&mut a), (true, false));
    assert!(!b.view().contacts[0].logo);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    let peer = super::message_tests::peer(&mut b);
    let held: Vec<_> = b.d.seats.iter().filter_map(|(st, _)| shown(st, &peer)).collect();
    assert!(!held.is_empty() && held.iter().all(|l| *l == good), "{} seats", held.len());
    for (st, _) in &mut b.d.seats {
        let here = shown(st, &peer).is_some();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        st.deferred_reply = Some(tx);
        let read = st.handle(molt_core::Command::ReadPartnerLogo { peer: peer.clone() }).and_then(|_| rx.try_recv().expect("an answer"));
        st.deferred_reply = None;
        assert_eq!(read.is_ok(), here);
        if let Ok(r) = read {
            assert!(matches!(r, molt_core::Reply::UploadBytes { bytes } if bytes == good));
        }
        let molt_core::Reply::DiplomacyContacts(v) = st.cmd_diplomacy_contacts().expect("view") else { panic!("contacts") };
        assert_eq!(v.contacts[0].logo, here);
    }
}

/// More than a partner's share is kept as a message and never as files.
#[test]
fn a_partner_cannot_fill_the_disk() {
    use molt_core::diplomacy::MessageState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    b.d.all(|st| st.session.settings.external_files_bytes = 1_000_000);
    let id = send_files(&mut a, &some_files());
    b.hear(&mut a);
    b.hear_aside(&mut a);
    b.pass(1_500);
    assert_eq!(files_whole(&b), [0, 0, 0]);
    let files = super::message_tests::rows_of(&b, 0, Folder::Inbox).remove(0).files;
    assert!(files.iter().all(|f| f.state == molt_core::ext_store::FileState::NoRoom), "{files:?}");
    assert!(!b.aside.iter().any(is_want), "it would not fit either");
    a.hear(&mut b);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Sending);
}

/// Whoever sends other bytes under a file's key is asked less and less often,
/// but never for the last time: any seat of ours could have sent them. A
/// restart is no way round it.
#[test]
fn a_file_that_came_wrong_too_often_rests_and_is_asked_for_again() {
    use base64::Engine as _;
    use molt_daokey::seal::Enclosure;
    use molt_net::file_plane::{ext_file_key, ext_files_key, seal_piece};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = [b"short".to_vec()];
    let id = send_files(&mut a, &all);
    b.hear(&mut a);
    let good = a.aside.remove(a.aside.iter().position(is_pieces).expect("sent"));
    let salt = super::book::content(a.seat().dip.ext.open.as_ref().expect("open").shelf.root(&hash_of(&id)).expect("held")).expect("its parts").salt.clone();
    let key = ext_file_key(&ext_files_key(&hash_of(&salt)), &hash_of(&sha256_hex(&all[0])));
    let Ok(Enclosure::Pieces { message, .. }) = Enclosure::decode(&good.envelopes[0]) else { panic!("pieces") };
    let with = |file: u8, sealed: Vec<Vec<u8>>| super::post::Parcel {
        peer: String::new(), relays: Vec::new(), nonce: good.nonce.clone(), inbox: good.inbox.clone(),
        envelopes: vec![Enclosure::Pieces { message, file, sealed }.encode().expect("fits")], root: String::new(), k: 0,
    };
    let sealed = |key: &[u8; 32], i: u32, of: u32, b: &[u8]| {
        base64::engine::general_purpose::STANDARD.decode(seal_piece(key, i, of, b).expect("seals")).expect("base64")
    };
    // no file there, no key, no such piece, another count, too long
    for bad in [
        with(1, vec![sealed(&key, 0, 1, b"short")]),
        with(0, vec![sealed(&[7; 32], 0, 1, b"short")]),
        with(0, vec![vec![9; 60]]),
        with(0, vec![sealed(&key, 1, 2, b"short")]),
        with(0, vec![sealed(&key, 0, 1, &[1; 40])]),
    ] {
        b.take_aside(&bad);
        b.pass(20);
    }
    assert_eq!(files_whole(&b), [0, 0, 0]);
    let wrong = with(0, vec![sealed(&key, 0, 1, b"other")]);
    let start_again = |b: &mut Dao| b.d.all(|st| {
        let (mut o, now) = (st.dip.ext.open.take().expect("open"), st.presence_now());
        assert!(st.ext_write(&mut o, now));
    });
    let took = |b: &mut Dao, load: &super::post::Parcel| {
        b.aside.clear();
        // to all three: who listens changes with the day
        for (st, _) in &mut b.d.seats {
            let mailbox = st.dip_mailbox_of(&load.nonce).expect("known");
            st.cmd_net_dip_mail(&mailbox, &molt_core::vault::SecretBytes(load.envelopes[0].to_vec()), None).expect("taken");
        }
        b.pass(30);
        files_whole(b).iter().any(|n| *n > 0)
    };
    for _ in 0..3 {
        assert!(!took(&mut b, &wrong));
    }
    for (rest, restart) in [(900, false), (3_600, true), (4 * 3_600, false), (6 * 3_600, true)] {
        if restart {
            start_again(&mut b);
            b.pass(10);
        }
        b.pass_by(rest - 200, 200, 2);
        assert!(!took(&mut b, &good), "{rest}: it rests");
        assert!(!b.aside.iter().any(is_want), "{rest}: nor is it asked for");
        b.pass_by(200 + 700, 50, 2);
        assert!(b.aside.iter().any(is_want), "{rest}: it is asked for again");
        assert!(!took(&mut b, &wrong));
    }
    b.pass_by(6 * 3_600, 200, 2);
    assert!(took(&mut b, &good), "and taken");
}

fn save(d: &mut Dao, caller: Caller, id: &str, sha256: &str, dest: &std::path::Path) -> Result<Vec<u8>, String> {
    let cmd = Command::ExternalFileSave {
        store: Book::Diplomacy,
        id: id.into(),
        version: None,
        sha256: sha256.into(),
        dest: Some(dest.to_string_lossy().into_owned()),
    };
    let st = d.seat();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    (st.deferred_reply, st.caller) = (Some(tx), caller);
    let r = st.handle(cmd);
    st.caller = Caller::Internal;
    let r = if st.deferred_reply.take().is_some() { r } else { rx.try_recv().expect("an answer") };
    let Reply::ExternalFileSaved { path, .. } = r.map_err(|e| e.to_string())? else { panic!("not saved") };
    Ok(std::fs::read(path).expect("written"))
}

/// Names go with the message; each file opens after its own check or release.
#[test]
fn a_partners_file_opens_after_its_message_and_itself() {
    use super::check_tests::{ask, judge, next, set_up};
    use molt_core::check::{CheckResult, CheckState};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let (tmp, all) = (tempfile::tempdir().expect("tmp"), some_files());
    let at = tmp.path().join("out");
    let sent = send_files(&mut a, &all);
    let sha = [sha256_hex(&all[0]), sha256_hex(&all[1])];
    assert_eq!(save(&mut a, Caller::Seat, &sent, &sha[1], &at).expect("our own"), all[1]);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    let row = |b: &mut Dao| {
        let q = Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
        let Reply::DiplomacyList(v) = ask(b, Caller::Seat, q).expect("a list") else { panic!("no list") };
        v.rows.into_iter().find(|r| !r.files.is_empty()).expect("listed")
    };
    let id = row(&mut b).id;
    assert!(row(&mut b).files.iter().all(|f| f.name.is_none() && f.mime.is_none()));
    let shut = "check: file not passed: the checker's OK or check_release";
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[1], &at).expect_err("unchecked"), shut);
    assert_eq!(save(&mut b, Caller::Window, &id, &sha[1], &at).expect("the member's"), all[1]);
    let mut said = Vec::new();
    while let Some(i) = next(&mut b) {
        if i.id != file_text_id(Book::Diplomacy, &sha[1]) {
            assert_eq!(save(&mut b, Caller::Seat, &id, &sha[1], &at).expect_err("not yet"), shut);
        }
        judge(&mut b, &i, CheckResult::Ok);
        said.extend(i.text.map(|t| t.0));
    }
    assert!(said.ends_with(&["see\n\nfiles:\n0.bin (application/octet-stream)\n1.bin (text/plain)".into(), "short".into()]), "{said:?}");
    let files = row(&mut b).files;
    assert_eq!(files.iter().map(|f| f.check).collect::<Vec<_>>(), [Some(CheckState::NotCheckable), Some(CheckState::Ok)]);
    assert_eq!(files[0].name.as_ref().expect("shown").0, "0.bin");
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[1], &at).expect("open"), all[1]);
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[0], &at).expect_err("nobody read it"), shut);
    let release = Command::CheckRelease { store: Book::Diplomacy, id: files[0].check_id.clone().expect("its name"), beside: None };
    ask(&mut b, Caller::Seat, release).expect("released");
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[0], &at).expect("open"), all[0]);
}

/// What members wrote about a message goes with a file of it the checker
/// rejected, until that is released; one nobody can check closes nothing.
#[test]
fn a_rejected_file_closes_what_members_wrote_about_its_message() {
    use super::check_tests::{ask, body, discuss, judge, newest, next, patch, read_by_agents, set_up, AGENTS};
    use super::message_tests::{peer, put_up};
    use molt_core::check::{CheckResult, CheckState};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    let name = file_text_id(Book::Diplomacy, &sha256_hex(&all[1]));
    let mut last = None;
    while let Some(i) = next(&mut b) {
        if i.id == name {
            last = Some(i);
            break;
        }
        judge(&mut b, &i, CheckResult::Ok);
    }
    let last = last.expect("the file");
    let listed = |b: &mut Dao, who, folder| {
        let q = Command::DiplomacyList { folder, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
        let Reply::DiplomacyList(v) = ask(b, who, q).expect("a list") else { panic!("no list") };
        v.rows
    };
    let id = listed(&mut b, Caller::Seat, Folder::Inbox).into_iter().find(|r| !r.files.is_empty()).expect("listed").id;
    let draft = put_up(&mut b, "of-the-draft", Some(&id))["id"].as_str().expect("id").to_string();
    let reply = newest(&mut b);
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to, 2_000).expect("put up");
    let limit = newest(&mut b);
    discuss(&mut b, 20, patch(reply), "of-the-reply");
    discuss(&mut b, 21, patch(limit), "of-the-limit");
    let seen = |b: &mut Dao| {
        let drafts = AGENTS.map(|who| body(ask(b, who, Command::DiplomacyRead { id: draft.clone() })).contains("of-the-draft"));
        assert!(drafts.iter().all(|d| *d == drafts[0]), "{drafts:?}");
        [drafts[0], read_by_agents(b, "of-the-reply"), read_by_agents(b, "of-the-limit")]
    };
    let own = |b: &mut Dao| listed(b, Caller::Seat, Folder::Inbox).into_iter().find(|r| r.id == id).expect("listed");
    assert_eq!(seen(&mut b), [true; 3], "one waits, one cannot be checked");
    judge(&mut b, &last, CheckResult::Rejected);
    assert_eq!(seen(&mut b), [false; 3]);
    let vote = b.seat().proposals[&reply].payload.clone();
    assert!(!b.seat().partner_vote_passed(&vote));
    let row = own(&mut b);
    assert!(!row.precheck.withheld && row.external.is_some_and(|e| e.text.is_some()), "its own words passed");
    assert_eq!(row.files[1].check, Some(CheckState::Rejected));
    ask(&mut b, Caller::Window, Command::CheckAgain { store: Book::Diplomacy, id: name.clone(), beside: None }).expect("again");
    assert_eq!(seen(&mut b), [false; 3], "until it passes");
    let i = next(&mut b).expect("it is out again");
    judge(&mut b, &i, CheckResult::Rejected);
    ask(&mut b, Caller::Seat, Command::CheckRelease { store: Book::Diplomacy, id: name, beside: None }).expect("released");
    assert_eq!(seen(&mut b), [true; 3]);
}

/// The partner's history is deleted with the file: what was said of it stays
/// closed.
#[test]
fn a_rejected_file_of_a_partner_that_went_stays_quoted() {
    use super::check_tests::{discuss, judge, newest, next, patch, read_by_agents, set_up};
    use super::message_tests::peer;
    use molt_core::check::CheckResult;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    let name = file_text_id(Book::Diplomacy, &sha256_hex(&all[1]));
    while let Some(i) = next(&mut b) {
        let word = if i.id == name { CheckResult::Rejected } else { CheckResult::Ok };
        judge(&mut b, &i, word);
    }
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to.clone(), 2_000).expect("put up");
    let limit = newest(&mut b);
    discuss(&mut b, 21, patch(limit), "of-the-limit");
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    b.decide(json!({ "op": "separate", "peer": to, "history": "delete" }));
    b.pass(600);
    b.seat().check_tick();
    b.pass(600);
    let held = b.seat().dip.ext.open.as_ref().map(|o| o.shelf.index().all_texts().count());
    assert_eq!(held, Some(0), "gone");
    assert!(!read_by_agents(&mut b, "of-the-limit"));
}

/// `b` got a message with a text file and another; the checker's items of it,
/// the file last.
fn received() -> (Dao, Vec<Vec<u8>>, molt_core::check::CheckItem, String) {
    use super::check_tests::{ask, judge, next, set_up};
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    super::message_tests::arm(&mut b, 0, &["external"]);
    let name = file_text_id(Book::Diplomacy, &sha256_hex(&all[1]));
    let file = loop {
        let i = next(&mut b).expect("the file comes");
        if i.id == name {
            break i;
        }
        judge(&mut b, &i, molt_core::check::CheckResult::Ok);
    };
    let q = Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
    let Reply::DiplomacyList(v) = ask(&mut b, Caller::Seat, q).expect("a list") else { panic!("no list") };
    let id = v.rows.into_iter().find(|r| !r.files.is_empty()).expect("listed").id;
    (b, all, file, id)
}

fn read(b: &mut Dao, id: &str) -> molt_core::diplomacy::MessageView {
    let Reply::DiplomacyMessage(m) = super::check_tests::ask(b, Caller::Seat, Command::DiplomacyRead { id: id.into() }).expect("read") else { panic!("none") };
    *m
}

/// The contact ended before the checker saw the file; what is kept of it can
/// still be opened.
#[test]
fn a_partners_file_whose_check_ended_is_released() {
    use molt_core::check::CheckState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut b, all, file, id) = received();
    b.seat().check.reset_workspace();
    // it passed, the file did not
    let text = (Book::Diplomacy, hash_of(&id));
    b.seat().check.file.edit_text(&text, |t| {
        t.judged = Some(crate::check::kept::Judged { digest: String::new(), word: crate::check::kept::Word::Ok, at: 0 });
    });
    assert_eq!(read(&mut b, &id).files[1].check, Some(CheckState::Waiting));
    let to = super::message_tests::peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    b.pass(600);
    assert_eq!(read(&mut b, &id).files[1].check, Some(CheckState::NotChecked));
    let release = Command::CheckRelease { store: Book::Diplomacy, id: file.id, beside: None };
    super::check_tests::ask(&mut b, Caller::Seat, release).expect("released");
    assert_eq!(read(&mut b, &id).files[1].check, Some(CheckState::Released));
    let tmp = tempfile::tempdir().expect("tmp");
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha256_hex(&all[1]), &tmp.path().join("out")).expect("open"), all[1]);
}

/// A message that was read is news again once a file of it opens, by OK or by
/// a release, until an agent looks at it.
#[test]
fn a_file_that_opens_later_wakes_for_a_message_already_read() {
    use super::check_tests::{ask, body, judge};
    use super::message_tests::woke;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut b, _, file, id) = received();
    let news = |b: &mut Dao| body(ask(b, Caller::Seat, Command::ReadActions)).contains(&id);
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"]);
    let other = read(&mut b, &id).files[0].check_id.clone().expect("its name");
    assert!(!news(&mut b) && woke(&mut b, 0).is_empty());
    judge(&mut b, &file, molt_core::check::CheckResult::Ok);
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"]);
    assert!(news(&mut b), "until it was read");
    ask(&mut b, Caller::Window, Command::DiplomacyRead { id: id.clone() }).expect("read");
    assert!(news(&mut b), "the member read it, no agent did");
    read(&mut b, &id);
    assert!(!news(&mut b));
    ask(&mut b, Caller::Window, Command::CheckRelease { store: Book::Diplomacy, id: other, beside: None }).expect("released");
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"], "one nobody could check");
    assert!(news(&mut b));
    read(&mut b, &id);
    b.pass(10);
    assert!(!news(&mut b) && woke(&mut b, 0).is_empty());
}

/// The files seat `i` is to publish for the others, by their size.
fn jobs(rt: &tokio::runtime::Runtime, d: &Dao, i: usize) -> Vec<u64> {
    use molt_net::supervisor::StateStore;
    let store = d.d.seats[i].0.file_store().expect("a store");
    let state = rt.block_on(async {
        // what the actor handed over goes in first
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        store.update(|_| false).await;
        store.load().await
    });
    let mut out: Vec<u64> = state.file_jobs.publish.iter().filter(|j| j.ext.is_some()).map(|j| j.size).collect();
    out.sort_unstable();
    out
}

/// What a listening seat has whole goes out to the others unasked, from one of
/// them.
#[test]
fn files_from_the_mailbox_go_out_to_the_own_seats() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    send_files(&mut a, &some_files());
    b.hear(&mut a);
    assert!((0..3).all(|i| jobs(&rt, &b, i).is_empty()), "nothing is here yet");
    b.hear_aside(&mut a);
    b.pass(60);
    let mut all: Vec<_> = (0..3).map(|i| jobs(&rt, &b, i)).collect();
    all.sort_unstable();
    assert_eq!(all, [vec![], vec![], vec![5, 500_000]]);
}

/// The listening seats of `d` in their order, by number.
fn listening(d: &Dao, peer: &str) -> Vec<usize> {
    let st = &d.d.seats[0].0;
    let at = st.dip_mailboxes(st.dip.ext.open.as_ref().expect("open"), d.d.now).remove(peer).expect("a mailbox");
    let names = st.dip_listeners(peer, &at.relays, d.d.now);
    names.iter().map(|n| d.d.seats.iter().position(|(st, _)| st.member() == *n).expect("a seat")).collect()
}

/// The one whose turn it is lacks a piece: the other listening seat hands the
/// files on in its place, later, as long as no receipt says who has them.
#[test]
fn the_only_seat_with_all_files_hands_them_on() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    send_files(&mut a, &some_files());
    b.hear(&mut a);
    let load = a.aside.remove(a.aside.iter().position(is_pieces).expect("sent"));
    let peer = super::message_tests::peer(&mut b);
    let line = listening(&b, &peer);
    for (n, i) in line.iter().enumerate() {
        for e in load.envelopes.iter().skip(1 - n) {
            b.d.seats[*i].0.cmd_net_dip_mail(&peer, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("taken");
        }
    }
    b.pass(60);
    let whole = files_whole(&b);
    assert!(whole[line[0]] < 2 && whole[line[1]] == 2, "{whole:?} {line:?}");
    assert!(jobs(&rt, &b, line[1]).is_empty(), "not its turn");
    b.pass(900);
    assert_eq!(jobs(&rt, &b, line[1]), [5, 500_000]);
}

/// The pieces under way in the lane, which a test without one never sees.
fn occupy(st: &mut State, peer: &str, root: [u8; 32]) {
    st.dip.post.beside.occupy(peer, root, &[]);
}

/// One partner gets the files of one message at a time; those of the next go
/// out when it is their turn, not a day later.
#[test]
fn files_of_a_second_message_wait_for_the_first() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = with_files();
    let peer = super::message_tests::peer(&mut a);
    a.d.all(|st| occupy(st, &peer, [9; 32]));
    send_files(&mut a, &[b"short".to_vec()]);
    a.pass(600);
    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).count(), 0, "the lane is taken");
    a.d.all(|st| st.dip.post.beside.release(&peer));
    a.pass(30);
    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).count(), 1);
    a.pass(600);
    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).count(), 1, "once");
}

/// A question that comes while other files go out is answered after them.
#[test]
fn a_want_waits_for_the_lane() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    send_files(&mut a, &some_files());
    b.hear(&mut a);
    a.aside.clear();
    let (peer, want) = (super::message_tests::peer(&mut a), b_want(&b, &a));
    a.d.all(|st| occupy(st, &peer, [9; 32]));
    a.take_aside(&want);
    a.pass(60);
    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).count(), 0);
    a.d.all(|st| st.dip.post.beside.release(&peer));
    a.pass(30);
    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).count(), 1);
}

/// Two questions about one message are one with the pieces of both, and one that
/// comes too soon after an answer waits.
#[test]
fn questions_about_one_message_add_up() {
    use molt_daokey::seal::{Enclosure, Range};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    send_files(&mut a, &some_files());
    b.hear(&mut a);
    a.aside.clear();
    let peer = super::message_tests::peer(&mut a);
    let of = |first: u32, end: u32| {
        let mut p = b_want(&b, &a);
        let Ok(Enclosure::Want { message, .. }) = Enclosure::decode(&p.envelopes[0]) else { panic!("a want") };
        p.envelopes = vec![Enclosure::Want { message, ranges: vec![Range { file: 0, first, end }] }.encode().expect("fits")];
        p
    };
    let (w02, w14, w57) = (of(0, 2), of(1, 4), of(5, 7));
    let sent = |a: &mut Dao| -> usize {
        let pieces = a.aside.iter().filter(|p| is_pieces(p)).flat_map(|p| &p.envelopes).map(|e| match Enclosure::decode(e) {
            Ok(Enclosure::Pieces { sealed, .. }) => sealed.len(),
            _ => 0,
        });
        let n = pieces.sum();
        a.aside.clear();
        n
    };
    a.d.all(|st| occupy(st, &peer, [9; 32]));
    a.take_aside(&w02);
    a.take_aside(&w14);
    a.d.all(|st| st.dip.post.beside.release(&peer));
    a.pass(30);
    assert_eq!(sent(&mut a), 4, "four pieces, each once");
    a.take_aside(&w02);
    a.take_aside(&w57);
    a.pass(60);
    assert_eq!(sent(&mut a), 0, "so soon");
    a.pass(400);
    assert_eq!(sent(&mut a), 2, "what it has not just been sent");
    // of the message under way only what still comes is left out
    a.pass(400);
    let st = &a.d.seats[0].0;
    let (root, _) = st.dip_loaded(st.dip.ext.open.as_ref().expect("open"), &peer, |_| true).expect("due");
    a.d.all(|st| st.dip.post.beside.occupy(&peer, root, &[(0, 3)]));
    a.take_aside(&w14);
    let asked: Vec<_> = a.d.seats.iter().map(|(st, _)| st.dip.post.beside.asked(&peer)).filter(|n| !n.is_empty()).collect();
    assert!(!asked.is_empty() && asked.iter().all(|n| *n == [(0, 1), (0, 2)]), "{asked:?}");
}

/// Seat `i` runs v0.2.1 now, as the others hear it.
fn older(d: &mut Dao, i: usize) {
    let (now, name) = (d.d.now, d.d.seats[i].0.member());
    d.d.all(|st| {
        if st.member() != name {
            st.cmd_net_mirror_decl(&name, true, 0, now + 9, Vec::new(), 0, "").expect("heard");
        }
    });
}

/// A seat whose build does not know these envelopes is not counted on to send
/// one: neither the word that files are no longer taken nor missing pieces.
#[test]
fn an_older_seat_is_not_elected() {
    use molt_daokey::seal::Enclosure;
    let rt = runtime();
    let _guard = rt.enter();
    let none = |p: &super::post::Parcel| p.envelopes.iter().any(|e| matches!(Enclosure::decode(e), Ok(Enclosure::Abilities { names, .. }) if names.is_empty()));
    let (mut a, _b) = with_files();
    let peer = super::message_tests::peer(&mut a);
    let turn = a.d.now / (3 * 86_400);
    let near = a.seat().roster();
    let first = super::post::order(&format!("able/{peer}/{turn}"), &near).remove(0);
    let i = a.d.seats.iter().position(|(st, _)| st.member() == first).expect("a seat");
    a.aside.clear();
    older(&mut a, i);
    for _ in 0..6 {
        a.d.now += 10;
        a.d.beat();
        for (j, (st, _)) in a.d.seats.iter_mut().enumerate() {
            let sent = std::mem::take(&mut st.dip.post.beside.out);
            // that build sends none of it
            a.aside.extend(sent.into_iter().filter(|_| i != j));
        }
    }
    assert_eq!(a.aside.iter().filter(|p| none(p)).count(), 1, "the partner hears it at once");
}

/// Two seats on v0.2.1 listen: the one that knows these envelopes listens too,
/// and answers.
#[test]
fn a_capable_seat_answers_though_others_listen() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    send_files(&mut a, &some_files());
    b.hear(&mut a);
    a.aside.clear();
    let peer = super::message_tests::peer(&mut a);
    let want = b_want(&b, &a);
    let old = listening(&a, &peer);
    old.iter().for_each(|i| older(&mut a, *i));
    let new = (0..3).find(|i| !old.contains(i)).expect("a third");
    let st = &a.d.seats[new].0;
    let at = st.dip_mailboxes(st.dip.ext.open.as_ref().expect("open"), a.d.now).remove(&peer).expect("a mailbox");
    assert!(st.dip_listens(&peer, &at.relays, a.d.now));
    let st = &mut a.d.seats[new].0;
    for e in &want.envelopes {
        st.cmd_net_dip_mail(&peer, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("taken");
    }
    assert_eq!(st.dip.post.beside.out.iter().filter(|p| is_pieces(p)).count(), 1);
}

/// Pieces of one file nobody has looked at yet keep no other from being asked for.
#[test]
fn a_file_not_looked_at_holds_up_no_question() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    let mut load = a.aside.remove(a.aside.iter().position(is_pieces).expect("sent"));
    load.envelopes.truncate(1);
    b.take_aside(&load);
    b.pass(30);
    // over a restart the pieces are on the disk and in nobody's memory
    b.d.reopen();
    b.pass(10);
    let root = *b.seat().dip.ext.open.as_ref().expect("open").files.as_ref().expect("files").awaited().iter().next().expect("awaited");
    let asks = |st: &State| st.dip.ext.open.as_ref().expect("open").files.as_ref().expect("files").mail_lacks(&root, 1 << 40);
    let known: Vec<_> = b.d.seats.iter().filter_map(|(st, _)| asks(st)).collect();
    assert_eq!(known.len(), 3, "every seat knows that the short one is missing");
    assert!(known.iter().all(|(r, _)| r.iter().any(|(file, ..)| *file == 1)), "{known:?}");
}

/// A file that became whole is no step back.
#[test]
fn a_whole_file_counts_all_its_pieces() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    let root = *b.seat().dip.ext.open.as_ref().expect("open").files.as_ref().expect("files").awaited().iter().next().expect("awaited");
    let held = |b: &Dao| b.d.seats[0].0.dip.ext.open.as_ref().expect("open").files.as_ref().expect("files").mail_lacks(&root, 1 << 40).map(|(_, held)| held);
    assert_eq!(held(&b), Some(0));
    lend(&mut b, &all[..1]);
    assert_eq!(held(&b), Some(12));
}

/// The daily share of a message is in the bytes that travel, for each seat that
/// answers: a last piece of one byte is as long as any.
#[test]
fn a_partner_gets_four_times_the_bytes_a_day() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = [(0..88_001u32).map(|i| i.to_le_bytes()[0]).collect::<Vec<u8>>()];
    send_files(&mut a, &all);
    b.hear(&mut a);
    a.pass(86_400 - a.d.now % 86_400);
    a.aside.clear();
    let with = |first: u32, end: u32| {
        use molt_daokey::seal::{Enclosure, Range};
        let mut p = b_want(&b, &a);
        let Ok(Enclosure::Want { message, .. }) = Enclosure::decode(&p.envelopes[0]) else { panic!("a want") };
        p.envelopes = vec![Enclosure::Want { message, ranges: vec![Range { file: 0, first, end }] }.encode().expect("fits")];
        p
    };
    let (last, whole) = (with(2, 3), with(0, 3));
    let bytes = |a: &Dao| -> u64 {
        use molt_daokey::seal::Enclosure;
        let pieces = a.aside.iter().flat_map(|p| &p.envelopes).filter_map(|e| match Enclosure::decode(e) {
            Ok(Enclosure::Pieces { sealed, .. }) => Some(sealed),
            _ => None,
        });
        pieces.flatten().map(|s| u64::try_from(s.len()).expect("fits")).sum()
    };
    // both listening seats answer
    let most = 2 * 4 * 3 * 44_100;
    for i in 0..30 {
        a.take_aside(if i < 9 { &last } else { &whole });
        a.pass(600);
    }
    assert!(bytes(&a) > most * 3 / 4 && bytes(&a) <= most, "{} of {most}", bytes(&a));
    // a seat counts in memory: started again it has its share once more
    a.d.reopen_seat(0);
    for _ in 0..30 {
        a.pass(600);
        a.take_aside(&whole);
    }
    // and the message goes out again after a day, asked for or not
    let again = 3 * 44_100;
    assert!(bytes(&a) <= most * 3 / 2 + again, "{} of {most}", bytes(&a));
}

/// The newest word counts though it says the same as the one before.
#[test]
fn a_late_word_of_the_partner_changes_nothing() {
    use molt_daokey::seal::Enclosure;
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let now = u32::try_from(a.d.now).expect("fits");
    let conn = hash_of(&molt_core::diplomacy::connection(&p.nonce, &p.ours));
    let say = |a: &mut Dao, at: u32, names: &str| {
        let e = Enclosure::Abilities { conn, card: 1, at, names: names.into() }.encode().expect("fits");
        a.seat().cmd_net_dip_mail(&p.peer, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("taken");
        a.pass(30);
        known(a, 0, &p.peer).map(|k| (k.1 - now, k.2.len()))
    };
    assert_eq!(say(&mut a, now, EXT_FILES_CAP), Some((0, 1)));
    assert_eq!(say(&mut a, now + 200, EXT_FILES_CAP), Some((200, 1)));
    assert_eq!(say(&mut a, now + 100, ""), Some((200, 1)), "older than what it said last");
    // two words of one moment: the higher bytes, whichever comes first
    assert_eq!(say(&mut a, now + 200, "zz"), Some((200, 1)));
    assert_eq!(known(&a, 0, &p.peer).map(|k| k.2), Some(vec!["zz".to_string()]));
    assert_eq!(say(&mut a, now + 200, EXT_FILES_CAP).map(|k| k.0), Some(200));
    assert_eq!(known(&a, 0, &p.peer).map(|k| k.2), Some(vec!["zz".to_string()]));
}

/// Card and word go separate ways: one about the next card waits for it.
#[test]
fn a_word_ahead_of_its_card_is_kept() {
    use molt_daokey::seal::Enclosure;
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let at = u32::try_from(a.d.now).expect("fits");
    let conn = hash_of(&molt_core::diplomacy::connection(&p.nonce, &p.ours));
    for (at, names) in [(at, EXT_FILES_CAP), (at - 5, "")] {
        let e = Enclosure::Abilities { conn, card: 2, at, names: names.into() }.encode().expect("fits");
        a.seat().cmd_net_dip_mail(&p.peer, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("taken");
    }
    a.pass(300);
    assert_eq!(known(&a, 0, &p.peer), None);
    // one about the present card, late
    let e = Enclosure::Abilities { conn, card: 1, at: at - 9, names: String::new() }.encode().expect("fits");
    a.seat().cmd_net_dip_mail(&p.peer, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("taken");
    a.pass(300);
    assert_eq!(known(&a, 0, &p.peer), Some((1, at - 9, Vec::new())));
    let card = p.card(2, "P", a.d.now + 300 * 86_400);
    p.mail(a.seat(), &card, None);
    a.pass(60);
    assert_eq!((0..3).map(|i| known(&a, i, &p.peer)).collect::<Vec<_>>(), vec![Some((2, at, vec![EXT_FILES_CAP.to_string()])); 3]);
}

/// A card of `p` that names this image.
fn card_with(p: &Ghost, rev: u32, sha: &str, till: u64) -> Statement {
    let s = p.card(rev, "P", till);
    let Said::Card(mut c) = s.said().clone() else { panic!("no card") };
    c.logo = Some(sha.to_string());
    Statement::new(&p.pk, None, None, Said::Card(c)).expect("card")
}

/// The card seat `i` has the logo of.
fn logo_card(a: &Dao, i: usize, p: &Ghost) -> Option<String> {
    let o = a.d.seats[i].0.dip.ext.open.as_ref().expect("open");
    logos(o.shelf.root(&hash_of(&beside_root(&p.peer)))?).next().map(|l| l.card.clone())
}

fn mail_logo(st: &mut State, p: &Ghost, image: &[u8]) {
    let e = molt_daokey::seal::Enclosure::Logo(image.to_vec()).encode().expect("fits");
    st.cmd_net_dip_mail(&p.peer, &molt_core::vault::SecretBytes(e.to_vec()), None).expect("taken");
}

/// The image belongs to one card, and one that is ahead of it waits, over the
/// mailbox and, as a record, over the group.
#[test]
fn a_logo_waits_for_its_card() {
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    let sha = sha256_hex(&good);
    for mailed in [true, false] {
        let mut a = Dao::new("Ada");
        let p = Ghost::new(&mut a, 1, "P");
        declare(&mut a, true);
        let c2 = card_with(&p, 2, &sha, a.d.now + 300 * 86_400);
        if mailed {
            mail_logo(&mut a.d.seats[1].0, &p, &good);
            a.pass(30);
            assert!((0..3).all(|i| logo_card(&a, i, &p).is_none()));
            p.mail(a.seat(), &c2, None);
        } else {
            p.mail(&mut a.d.seats[1].0, &c2, None);
            mail_logo(&mut a.d.seats[1].0, &p, &good);
            assert_eq!(logo_card(&a, 1, &p), Some(c2.digest()));
            let (me, early) = (a.d.seats[1].0.member(), image(&a, 1, &p, &c2, &sha));
            hand(&mut a.d.seats[2].0, &me, &early);
            assert_eq!(logo_card(&a, 2, &p), None, "it has no such card");
        }
        a.pass(120);
        assert!((0..3).all(|i| logo_card(&a, i, &p) == Some(c2.digest())), "mailed: {mailed}");
        let has: Vec<usize> = (0..3).filter(|i| shown(&a.d.seats[*i].0, &p.peer).as_ref() == Some(&good)).collect();
        assert_eq!(has, [1], "the others fetch it");
    }
}

/// The next card names the same image: who has it says so, and the partner need
/// not send it again. Until then no seat shows it.
#[test]
fn a_seat_with_the_logo_renews_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    let sha = sha256_hex(&good);
    for holder in 0..3 {
        let mut a = Dao::new("Ada");
        let p = Ghost::new(&mut a, 1, "P");
        declare(&mut a, true);
        let till = a.d.now + 300 * 86_400;
        let (c2, c3) = (card_with(&p, 2, &sha, till), card_with(&p, 3, &sha, till));
        p.mail(a.seat(), &c2, None);
        a.pass(60);
        mail_logo(&mut a.d.seats[holder].0, &p, &good);
        a.pass(60);
        let l2 = image(&a, 1, &p, &c2, &sha);
        let l3 = image(&a, 1, &p, &c3, &sha);
        assert_eq!(judge(a.seat(), &l3), Verdict::Wait, "no such card");
        p.mail(&mut a.d.seats[holder].0, &c3, None);
        assert_eq!(shown(&a.d.seats[holder].0, &p.peer), None, "that card is over");
        a.pass(300);
        assert_eq!((0..3).map(|i| logo_card(&a, i, &p)).collect::<Vec<_>>(), vec![Some(c3.digest()); 3], "{holder}");
        assert_eq!(shown(&a.d.seats[holder].0, &p.peer).as_ref(), Some(&good));
        let went = |i: usize| a.d.seats[i].0.dip.ext.open.as_ref().and_then(|o| o.files.as_ref()).map_or(0, |f| f.__went().len());
        assert_eq!((0..3).map(went).sum::<usize>(), 1, "the image goes out once");
        assert_eq!(judge(a.seat(), &l2), Verdict::Wait, "that card is over");
    }
}

/// Another seat's word about an image is not the image: it is taken from the
/// partner, and goes out to the others.
#[test]
fn an_image_is_taken_though_its_record_is_here() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let good = picture(64, image::ImageFormat::Png);
    let sha = sha256_hex(&good);
    let c2 = card_with(&p, 2, &sha, a.d.now + 300 * 86_400);
    p.mail(a.seat(), &c2, None);
    a.pass(60);
    let size = u64::try_from(good.len()).expect("fits");
    let (me, l) = (a.d.seats[1].0.member(), sized_image(&a, 1, &p, &c2, &sha, size));
    hand(a.seat(), &me, &l);
    a.pass(60);
    assert_eq!((logo_card(&a, 0, &p), shown(a.seat(), &p.peer)), (Some(c2.digest()), None));
    mail_logo(a.seat(), &p, &good);
    a.pass(30);
    assert_eq!(shown(a.seat(), &p.peer), Some(good.clone()));
    assert_eq!(jobs(&rt, &a, 0), [size]);
}

/// While the disk works on the image the card names, a late one changes
/// nothing; it waits for a card of its own. Of two that fit no card yet the
/// newer waits. One the card no longer names makes way, and its room comes back.
#[test]
fn the_image_of_the_present_card_goes_first() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let till = a.d.now + 300 * 86_400;
    let (one, two) = (picture(64, image::ImageFormat::Png), picture(48, image::ImageFormat::Png));
    let (c2, c3) = (card_with(&p, 2, &sha256_hex(&one), till), card_with(&p, 3, &sha256_hex(&two), till));
    p.mail(a.seat(), &c2, None);
    a.pass(30);
    let begin = |st: &mut State, image: &[u8]| {
        let size = u64::try_from(image.len()).expect("fits");
        let (ticket, blobs) = st.ext_file_begin::<Diplomacy>(&p.peer, false, size).expect("room");
        let mut w = blobs.stage(size).expect("stage");
        w.push(image).expect("push");
        (st.dip.post.beside.staging(&p.peer, ticket, image), w)
    };
    let (say, w) = begin(a.seat(), &one);
    mail_logo(a.seat(), &p, &two);
    a.pass(30);
    assert!(say.send(Ok(w.finish().expect("whole"))).is_ok(), "nobody waits for it any more");
    a.pass(30);
    assert_eq!(shown(a.seat(), &p.peer).as_ref(), Some(&one));
    // the other one waited for its card
    p.mail(a.seat(), &c3, None);
    a.pass(60);
    assert_eq!(shown(a.seat(), &p.peer).as_ref(), Some(&two));

    // the disk is at one of a card that is over by now
    let three = picture(32, image::ImageFormat::Png);
    let (say, w) = begin(a.seat(), &one);
    p.mail(a.seat(), &card_with(&p, 4, &sha256_hex(&three), till), None);
    a.pass(10);
    mail_logo(a.seat(), &p, &three);
    assert!(say.send(Ok(w.finish().expect("whole"))).is_err(), "it made way");
    a.pass(60);
    assert_eq!(shown(a.seat(), &p.peer).as_ref(), Some(&three));
    let st = a.seat();
    let free = (0..8).take_while(|_| st.ext_file_begin::<Diplomacy>(&p.peer, false, 100).is_ok()).count();
    assert_eq!(free, 4, "no place is left taken");
}

const FOUR: [&str; 4] = ["a", "b", "c", "d"];

/// Four seats, two of them sign, and a profile that shows the logo; the
/// seats `old` are on v0.2.1.
fn four(old: &[usize]) -> Dao {
    let mut a = Dao::of(super::drive_tests::Desk::of(&FOUR, 2, &[molt_core::diplomacy::DIPLOMACY_FEATURE]), "Ada");
    update(&mut a, old);
    vote_image(&mut a, &picture(64, image::ImageFormat::Png));
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "", "logo": true }));
    a
}

/// All seats but `old` are on this build, and every seat knows.
fn update(a: &mut Dao, old: &[usize]) {
    let able: Vec<&str> = (0..4).filter(|i| !old.contains(i)).map(|i| FOUR[i]).collect();
    for i in 0..4 {
        a.d.seats[i].0.dip.post.beside.v021 = old.contains(&i);
        declare_to(a, i, &able);
    }
}

/// The logos on the cards signed in these hours, the oldest first.
fn cards_of(a: &mut Dao, hours: u64) -> Vec<Option<String>> {
    let mut all = std::collections::BTreeMap::new();
    let mut look = |a: &Dao, new: bool| {
        for (st, _) in &a.d.seats {
            let o = st.dip.ext.open.as_ref().expect("open");
            for c in st.dip_own_cards(o) {
                all.entry((c.card.rev, c.digest.clone())).or_insert((new, c.card.logo.clone()));
            }
        }
    };
    look(a, false);
    for _ in 0..hours * 6 {
        a.pass_by(600, 200, 3);
        look(a, true);
    }
    all.into_values().filter(|(new, _)| *new).map(|(_, l)| l).collect()
}

fn on_card(a: &Dao) -> Vec<Option<String>> {
    let of = |st: &State| st.dip_own_card(st.dip.ext.open.as_ref().expect("open"), a.d.now).expect("a card").card.logo;
    a.d.seats.iter().map(|(st, _)| of(st)).collect()
}

/// v0.2.1 names no logo: while a seat is on it no card of ours does, or its
/// seats and ours would each have their own card signed in turn.
#[test]
fn a_card_shows_the_logo_once_every_seat_can() {
    let rt = runtime();
    let _guard = rt.enter();
    let sha = Some(sha256_hex(&picture(64, image::ImageFormat::Png)));
    let mut a = four(&[2, 3]);
    let signed = cards_of(&mut a, 6);
    assert!(signed.len() <= 1 && signed.iter().all(Option::is_none), "{signed:?}");
    assert_eq!(a.view().logo_waits.as_deref(), Some("c, d"));
    assert!(!a.seat().dip_logo_unfit(), "nothing is wrong with it");
    update(&mut a, &[3]);
    assert_eq!(cards_of(&mut a, 3), []);
    update(&mut a, &[]);
    assert_eq!(cards_of(&mut a, 6), std::slice::from_ref(&sha));
    assert_eq!(on_card(&a), vec![sha.clone(); 4]);
    assert_eq!(a.view().logo_waits, None);
    // two go back: those that stay sign no other card for the logo's sake
    update(&mut a, &[2, 3]);
    let signed = cards_of(&mut a, 12);
    assert!(signed.len() <= 1, "{signed:?}");
}

/// Some seats hear of the last update hours before the others.
#[test]
fn seats_that_heard_different_things_sign_one_card() {
    let rt = runtime();
    let _guard = rt.enter();
    let sha = Some(sha256_hex(&picture(64, image::ImageFormat::Png)));
    for knows in [vec![0], vec![0, 1], vec![1, 2, 3]] {
        let mut a = four(&[3]);
        cards_of(&mut a, 1);
        a.d.seats[3].0.dip.post.beside.v021 = false;
        for i in &knows {
            declare_to(&mut a, *i, &FOUR);
        }
        let mut signed = cards_of(&mut a, 4);
        update(&mut a, &[]);
        signed.extend(cards_of(&mut a, 4));
        assert_eq!(signed, std::slice::from_ref(&sha), "{knows:?}");
        assert_eq!(on_card(&a), vec![sha.clone(); 4], "{knows:?}");
        // one seat forgot what it heard, as after a restore
        declare_to(&mut a, 0, &FOUR[..3]);
        assert_eq!(cards_of(&mut a, 4), [], "{knows:?}");
    }
}

/// The vote that takes the logo off holds with a seat on v0.2.1 too.
#[test]
fn a_logo_voted_off_leaves_the_card_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = four(&[]);
    cards_of(&mut a, 2);
    assert!(on_card(&a).iter().all(Option::is_some));
    update(&mut a, &[3]);
    a.decide(json!({ "op": "profile", "rev": 3, "name": "Ada", "desc": "", "logo": false }));
    assert_eq!(cards_of(&mut a, 6), [None]);
    assert_eq!(on_card(&a), vec![None; 4]);
    update(&mut a, &[]);
    assert_eq!(cards_of(&mut a, 3), []);
}

/// The disk works on an image while others come: also at its last step.
#[test]
fn an_image_that_is_being_kept_is_not_displaced() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let (one, two) = (picture(64, image::ImageFormat::Png), picture(48, image::ImageFormat::Png));
    let c2 = card_with(&p, 2, &sha256_hex(&one), a.d.now + 300 * 86_400);
    p.mail(a.seat(), &c2, None);
    a.pass(30);
    let (say, blob, scope) = being_kept(a.seat(), &p.peer, &one);
    mail_logo(a.seat(), &p, &two);
    a.pass(60);
    assert_eq!((shown(a.seat(), &p.peer), logo_card(&a, 0, &p)), (None, None), "it is not kept yet");
    blob.keep(&scope).expect("kept");
    say.send(Ok(())).expect("it waits");
    a.pass(30);
    assert_eq!(shown(a.seat(), &p.peer), Some(one));
}

/// An image of `peer` on its last step to the disk.
fn being_kept(st: &mut State, peer: &str, image: &[u8]) -> (tokio::sync::oneshot::Sender<std::io::Result<()>>, molt_storage::ext_blobs::StagedBlob, String) {
    let size = u64::try_from(image.len()).expect("fits");
    let (ticket, blobs) = st.ext_file_begin::<Diplomacy>(peer, false, size).expect("room");
    let mut w = blobs.stage(size).expect("stage");
    w.push(image).expect("push");
    let blob = w.finish().expect("whole");
    let Ok(crate::ext_store::files::Placed::At(scope)) = st.ext_file_place::<Diplomacy>(ticket, &blob) else { panic!("not here before") };
    (st.dip.post.beside.keeping(peer, ticket, image), blob, scope)
}

/// The partner sends it again only with its next turn, days later.
#[test]
fn an_image_the_disk_failed_on_is_tried_again() {
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    let size = u64::try_from(good.len()).expect("fits");
    let full = || std::io::Error::from(std::io::ErrorKind::StorageFull);
    for case in ["staging", "keeping", "record", "never", "wrong"] {
        let mut a = Dao::new("Ada");
        let p = Ghost::new(&mut a, 1, "P");
        declare(&mut a, true);
        let c2 = card_with(&p, 2, &sha256_hex(&good), a.d.now + 300 * 86_400);
        p.mail(a.seat(), &c2, None);
        a.pass(30);
        match case {
            "staging" | "wrong" => {
                let (ticket, _) = a.seat().ext_file_begin::<Diplomacy>(&p.peer, false, size).expect("room");
                let say = a.seat().dip.post.beside.staging(&p.peer, ticket, &good);
                let e = if case == "wrong" { std::io::ErrorKind::InvalidData.into() } else { full() };
                assert!(say.send(Err(e)).is_ok());
            }
            "keeping" => {
                let (say, _, _) = being_kept(a.seat(), &p.peer, &good);
                say.send(Err(full())).expect("it waits");
            }
            "record" => {
                let (say, blob, scope) = being_kept(a.seat(), &p.peer, &good);
                blob.keep(&scope).expect("kept");
                declare(&mut a, false);
                say.send(Ok(())).expect("it waits");
            }
            _ => {
                let blobs = a.seat().ext_file_begin::<Diplomacy>(&p.peer, false, 1).expect("room").1;
                blobs.__room(Some(0));
                mail_logo(a.seat(), &p, &good);
            }
        }
        a.pass(20);
        assert_eq!(shown(a.seat(), &p.peer), None, "{case}: not at once");
        declare(&mut a, true);
        if case == "never" {
            a.pass_by(86_400, 600, 2);
            let blobs = a.seat().ext_file_begin::<Diplomacy>(&p.peer, false, 1).expect("room").1;
            blobs.__room(None);
        }
        a.pass_by(6 * 3_600, 300, 3);
        let there = !["never", "wrong"].contains(&case);
        assert_eq!(shown(a.seat(), &p.peer).is_some(), there, "{case}");
    }
}

/// The size under which a record names an image is one seat's word, and no part
/// of what the partner signed: a wrong one keeps no seat from the image, whoever
/// says it and whenever.
#[test]
fn a_wrong_size_keeps_no_seat_from_the_logo() {
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    let (sha, size) = (sha256_hex(&good), u64::try_from(good.len()).expect("fits"));
    for liar in 0..3usize {
        for (when, wrong) in [("before", size + 1), ("after", 100_000), ("next card", size - 1), ("next card", 100_000), ("instead", 0)] {
            let mut a = Dao::new("Ada");
            let p = Ghost::new(&mut a, 1, "P");
            declare(&mut a, true);
            let till = a.d.now + 300 * 86_400;
            let (c2, c3) = (card_with(&p, 2, &sha, till), card_with(&p, 3, &sha, till));
            let holder = (liar + 1) % 3;
            let me = a.d.seats[liar].0.member();
            let say = |a: &mut Dao, rec: &DipRecord| (0..3).filter(|i| *i != liar).for_each(|i| hand(&mut a.d.seats[i].0, &me, rec));
            p.mail(&mut a.d.seats[holder].0, &c2, None);
            a.pass(60);
            if when == "before" {
                let lie = sized_image(&a, liar, &p, &c2, &sha, wrong);
                say(&mut a, &lie);
                a.pass(60);
            }
            let first = if when == "instead" { liar } else { holder };
            mail_logo(&mut a.d.seats[first].0, &p, &good);
            a.pass(60);
            lend(&mut a, std::slice::from_ref(&good));
            match when {
                "after" => {
                    let lie = sized_image(&a, liar, &p, &c2, &sha, wrong);
                    say(&mut a, &lie);
                }
                "next card" => {
                    (0..3).for_each(|i| p.mail(&mut a.d.seats[i].0, &c3, None));
                    let lie = sized_image(&a, liar, &p, &c3, &sha, wrong);
                    say(&mut a, &lie);
                }
                // it said the right one before
                "instead" => (1..9).map(|n| sized_image(&a, liar, &p, &c2, &sha, n)).collect::<Vec<_>>().iter().for_each(|lie| say(&mut a, lie)),
                _ => {}
            }
            a.pass(300);
            lend(&mut a, std::slice::from_ref(&good));
            a.pass(120);
            let has: Vec<bool> = (0..3).map(|i| shown(&a.d.seats[i].0, &p.peer).as_ref() == Some(&good)).collect();
            assert_eq!(has, [true; 3], "{liar} lies {when}: {wrong}");
            for (st, _) in &a.d.seats {
                let o = st.dip.ext.open.as_ref().expect("open");
                assert!(o.files.as_ref().expect("files").wanted().is_empty(), "{liar} lies {when}: {wrong}: nothing is left to fetch");
            }
            let rows: Vec<_> = (0..3).map(|i| a.d.seats[i].0.dip.ext.open.as_ref().expect("open").shelf.rows()).collect();
            assert!(rows.iter().all(|r| *r == rows[0]), "{liar} lies {when}: the seats hold the same");
        }
    }
}

/// Whatever comes first, the same records stay.
#[test]
fn the_records_of_a_logo_come_to_the_same_in_every_order() {
    let rt = runtime();
    let _guard = rt.enter();
    let sha = sha256_hex(b"one");
    let mut ends = std::collections::BTreeSet::new();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let c2 = card_with(&p, 2, &sha, a.d.now + 300 * 86_400);
    p.mail(a.seat(), &c2, None);
    a.pass(60);
    let recs = [(0, 3), (0, 4), (1, 3), (2, 5)].map(|(seat, size)| sized_image(&a, seat, &p, &c2, &sha, size));
    let id = hash_of(&beside_root(&p.peer));
    for n in 0..256usize {
        let order = [n % 4, n / 4 % 4, n / 16 % 4, n / 64];
        if (0..4).any(|i| !order.contains(&i)) {
            continue;
        }
        let open = |a: &mut Dao| a.seat().dip.ext.open.as_mut().expect("open").shelf.root(&id).map(|e| e.digest());
        a.seat().dip.ext.open.as_mut().expect("open").shelf.discard(&id);
        for i in order {
            judge(a.seat(), &recs[i]);
        }
        ends.insert(open(&mut a));
    }
    assert_eq!(ends.len(), 1);
}

/// Several records name one image: one that goes takes nothing from the others.
#[test]
fn an_image_is_served_as_long_as_one_record_names_it() {
    use molt_net::file_plane::{ext_file_series, ext_files_key};
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    let (sha, size) = (sha256_hex(&good), u64::try_from(good.len()).expect("fits"));
    for goes in [1, 2] {
        let mut a = Dao::new("Ada");
        let p = Ghost::new(&mut a, 1, "P");
        declare(&mut a, true);
        let c2 = card_with(&p, 2, &sha, a.d.now + 300 * 86_400);
        p.mail(a.seat(), &c2, None);
        a.pass(60);
        mail_logo(a.seat(), &p, &good);
        let tell = |a: &mut Dao, by: usize, size: u64| {
            let (me, rec) = (a.d.seats[by].0.member(), sized_image(a, by, &p, &c2, &sha, size));
            hand(a.seat(), &me, &rec);
        };
        (1..3).for_each(|by| tell(&mut a, by, size));
        a.pass(60);
        let sizes = |a: &Dao| -> Vec<u64> {
            let o = a.d.seats[0].0.dip.ext.open.as_ref().expect("open");
            logos(o.shelf.root(&hash_of(&beside_root(&p.peer))).expect("held")).map(|l| l.file.size).collect()
        };
        assert_eq!(sizes(&a), [size; 3]);
        (3..20).for_each(|n| tell(&mut a, goes, n));
        a.pass(10);
        assert_eq!(sizes(&a).iter().filter(|n| **n == size).count(), 2);
        let series = molt_core::MessageId(ext_file_series(&ext_files_key(&hash_of(&c2.digest())), &hash_of(&sha), size));
        let asker = a.d.seats[1].0.member();
        assert!(a.seat().serve_ext_files(&asker, series, &[(0, 0)]), "{goes}");
        assert_eq!(shown(a.seat(), &p.peer).as_ref(), Some(&good));
    }
}

/// What did not go out is no word said: it is said again, less often each time,
/// and then no more.
#[test]
fn a_word_that_did_not_go_out_is_said_again() {
    use molt_daokey::seal::Enclosure;
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    let has_logo = |p: &super::post::Parcel| p.envelopes.iter().any(|e| matches!(Enclosure::decode(e), Ok(Enclosure::Logo(_))));
    let (mut a, mut b) = with_files();
    vote_image(&mut a, &good);
    a.d.all(|st| st.dip.post.beside.lost = 3);
    a.seat().cmd_diplomacy_profile("Ada".into(), String::new(), Some(true)).expect("put up");
    let put = a.seat().proposals.values().find(|p| p.payload["op"] == "profile" && p.payload["logo"] == true).expect("a card").payload.clone();
    a.decide(put);
    a.aside.clear();
    a.pass_by(120, 20, 2);
    assert!(!a.aside.iter().any(has_logo), "lost");
    a.pass_by(1_800, 20, 2);
    assert_eq!(a.aside.iter().filter(|p| has_logo(p)).count(), 1);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    let peer = super::message_tests::peer(&mut b);
    assert!(b.d.seats.iter().any(|(st, _)| shown(st, &peer).as_ref() == Some(&good)));
}

/// The names in each word among `parcels`; a word on the switch comes alone.
fn words(parcels: &[super::post::Parcel]) -> Vec<Vec<String>> {
    use molt_daokey::seal::Enclosure;
    let of = |p: &super::post::Parcel| {
        let all: Vec<_> = p.envelopes.iter().map(|e| Enclosure::decode(e).expect("reads")).collect();
        match all.as_slice() {
            [Enclosure::Abilities { names, .. }] => names.lines().map(str::to_string).collect(),
            other => panic!("{} envelopes", other.len()),
        }
    };
    parcels.iter().map(of).collect()
}

fn said(d: &mut Dao) -> Option<molt_core::diplomacy::ModeValue> {
    d.view().contacts[0].mode_said
}

#[test]
fn a_partner_reads_that_we_are_paused_and_that_we_go_on() {
    use molt_core::diplomacy::ModeValue;
    use molt_core::ext_store::SAYS_PAUSED;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    vote_image(&mut a, &picture(64, image::ImageFormat::Png));
    a.pass(60);
    a.aside.clear();
    a.out.clear();
    a.mode("paused");
    a.pass(60);
    assert_eq!(words(&a.aside), [[SAYS_PAUSED, EXT_FILES_CAP]], "one seat, once, the state and what it can take");
    assert!(a.out.is_empty(), "nothing signed goes");
    b.hear_aside(&mut a);
    for (st, _) in &mut b.d.seats {
        let Ok(Reply::DiplomacyContacts(v)) = st.cmd_diplomacy_contacts() else { panic!("no view") };
        assert_eq!((v.contacts[0].mode_said, v.contacts[0].takes_files), (Some(ModeValue::Paused), true), "every seat");
    }

    // it is shown and holds nothing back
    b.out.clear();
    let sent = super::message_tests::say(&mut b, "still there");
    b.pass(60);
    assert!(b.out.iter().any(|p| super::contact_tests::said(p).iter().any(|s| matches!(s.said(), Said::Message { .. }))), "{sent}");

    a.aside.clear();
    a.mode("on");
    a.pass(60);
    b.hear_aside(&mut a);
    assert_eq!((said(&mut b), b.view().contacts[0].takes_files), (None, true));
}

#[test]
fn a_switch_off_is_said_and_said_again() {
    use molt_core::diplomacy::ModeValue;
    use molt_core::ext_store::SAYS_OFF;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    a.aside.clear();
    a.d.all(|st| st.dip.post.beside.away = true);
    a.mode("off");
    a.pass(300);
    assert!(a.aside.is_empty());
    a.d.all(|st| st.dip.post.beside.away = false);
    a.pass(2_100);
    assert_eq!(words(&a.aside), [[SAYS_OFF, EXT_FILES_CAP]; 2], "also when a relay was away first");
    b.pass(2_400);
    b.hear_aside(&mut a);
    assert_eq!(said(&mut b), Some(ModeValue::Off));
    a.pass_by(9 * 86_400, 3_600, 2);
    assert!(a.aside.is_empty(), "and then no more");
    b.pass_by(31 * 86_400, 86_400, 2);
    assert_eq!(said(&mut b), None, "an old word is not believed");
}

/// A word still on its way is not cut off by the next one.
#[test]
fn a_switch_off_under_way_is_not_said_beside_itself() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = with_files();
    let peer = super::message_tests::peer(&mut a);
    a.aside.clear();
    a.d.all(|st| st.dip.post.beside.hangs = true);
    a.mode("off");
    a.pass(60);
    assert_eq!(a.aside.len(), 1);
    // another seat's news of the partner
    let card = {
        let st = a.seat();
        let o = st.dip.ext.open.as_ref().expect("open");
        super::contact::card_of(o, &st.dip_contacts()[0].1.pk).expect("a card").card.rev
    };
    let (via, rid) = (a.seat().member(), a.seat().republic_id());
    let mut r = PartnerAbilities { peer, card, at: u32::try_from(a.d.now).expect("fits"), names: Vec::new(), via: via.clone(), sig: String::new() };
    r.sig = identity_sign(a.d.b.key(&via), &r.signed_bytes(&rid));
    a.d.all(|st| st.ext_put::<Diplomacy>(vec![DipRecord::Abilities(r.clone())]).expect("taken"));
    a.pass(60);
    assert_eq!(a.aside.len(), 1);
}

/// Our DAO decides on another description: the next card.
fn describe(a: &mut Dao, desc: &str) {
    a.seat().cmd_diplomacy_profile("Ada".into(), desc.into(), None).expect("put up");
    let put = a.seat().proposals.values().filter(|p| p.payload["op"] == "profile").max_by_key(|p| p.payload["rev"].as_u64()).expect("a card").payload.clone();
    a.decide(put);
}

fn card_of_ours(a: &mut Dao) -> u32 {
    let now = a.d.now;
    let st = a.seat();
    st.dip_own_card(st.dip.ext.open.as_ref().expect("open"), now).expect("a card").card.rev
}

/// Our newest card never got there: the pause is read all the same, and what
/// the partner knew of our builds stays.
#[test]
fn a_pause_is_read_without_our_newest_card() {
    use molt_core::diplomacy::ModeValue;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let first = card_of_ours(&mut a);
    a.pass(1_200);
    describe(&mut a, "bakes");
    a.pass(300);
    assert!(card_of_ours(&mut a) > first, "signed");
    b.pass(1_500);
    a.out.clear();
    a.aside.clear();
    a.mode("paused");
    a.pass(60);
    b.hear_aside(&mut a);
    assert_eq!((said(&mut b), b.view().contacts[0].takes_files), (Some(ModeValue::Paused), true));
    a.mode("on");
    a.pass(60);
    b.pass(60);
    b.hear_aside(&mut a);
    assert_eq!((said(&mut b), b.view().contacts[0].takes_files), (None, true));
}

/// The partner has our newest card, and we never heard so.
#[test]
fn a_pause_is_read_though_the_answer_to_our_card_was_lost() {
    use molt_core::diplomacy::ModeValue;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let first = card_of_ours(&mut a);
    a.pass(1_200);
    describe(&mut a, "bakes");
    a.pass(300);
    assert!(card_of_ours(&mut a) > first, "signed");
    b.pass(1_500);
    b.hear(&mut a);
    a.aside.clear();
    a.mode("paused");
    a.pass(60);
    b.hear_aside(&mut a);
    assert_eq!(said(&mut b), Some(ModeValue::Paused));
}

/// No card of the new key is signed in a pause.
#[test]
fn a_pause_is_said_after_a_new_key() {
    use molt_core::diplomacy::ModeValue;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    a.mode("paused");
    a.pass(60);
    super::rekey_tests::renew(&mut a, 2);
    let st = a.seat();
    assert!(st.dip_own_cards(st.dip.ext.open.as_ref().expect("open")).next().is_none());
    a.aside.clear();
    a.pass_by(4 * 86_400, 21_600, 2);
    b.pass_by(a.d.now - b.d.now, 21_600, 2);
    b.hear_aside(&mut a);
    assert_eq!(said(&mut b), Some(ModeValue::Paused));
}

/// `b` has heard from a seat of `a` with a clock five minutes ahead.
fn hear_ahead(a: &mut Dao, b: &mut Dao, names: &[&str]) {
    let (peer, card, via) = (super::message_tests::peer(b), card_of_ours(a), b.seat().member());
    let names = names.iter().map(|n| (*n).to_string()).collect();
    let mut r = PartnerAbilities { peer, card, at: u32::try_from(b.d.now + 300).expect("fits"), names, via: via.clone(), sig: String::new() };
    let rid = b.seat().republic_id();
    r.sig = identity_sign(b.d.b.key(&via), &r.signed_bytes(&rid));
    b.seat().ext_put::<Diplomacy>(vec![DipRecord::Abilities(r)]).expect("taken");
    b.pass(20);
}

/// The change to `value` is hidden by a word before it, and is seen after ten
/// minutes.
fn seen_later(value: &str, restarts: bool) {
    use molt_core::diplomacy::ModeValue;
    use molt_core::ext_store::SAYS_PAUSED;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    a.mode("paused");
    a.pass(60);
    a.aside.clear();
    hear_ahead(&mut a, &mut b, &[SAYS_PAUSED, EXT_FILES_CAP]);
    a.mode(value);
    if restarts {
        a.d.all(|st| st.dip.post.beside = super::beside::Beside::default());
    }
    a.pass(60);
    b.hear_aside(&mut a);
    assert_eq!(said(&mut b), Some(ModeValue::Paused), "the older word lost");
    a.pass(900);
    b.pass(900);
    b.hear_aside(&mut a);
    assert_eq!(said(&mut b), (value == "off").then_some(ModeValue::Off));
}

#[test]
fn going_on_is_said_again_when_a_clock_was_ahead() {
    seen_later("on", false);
}

#[test]
fn going_on_is_said_again_after_a_restart() {
    seen_later("on", true);
}

#[test]
fn a_switch_off_is_seen_though_a_clock_was_ahead() {
    seen_later("off", false);
}

/// What rested after a failure before says nothing of a new vote.
#[test]
fn a_new_vote_on_the_switch_is_said_at_once() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = with_files();
    a.d.all(|st| st.dip.post.beside.away = true);
    a.mode("paused");
    a.pass(1_800);
    a.aside.clear();
    a.d.all(|st| st.dip.post.beside.away = false);
    a.mode("on");
    a.pass(20);
    assert_eq!(words(&a.aside), [[EXT_FILES_CAP]]);
}

/// Also when our cards have ended meanwhile: none is signed in a pause.
#[test]
fn a_long_pause_is_said_again() {
    use molt_core::diplomacy::ModeValue;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let first = card_of_ours(&mut a);
    a.pass(1_200);
    describe(&mut a, "bakes");
    for _ in 0..3 {
        a.pass(300);
        b.hear(&mut a);
        b.pass(120);
        a.hear(&mut b);
    }
    assert!(card_of_ours(&mut a) > first);
    a.mode("paused");
    for day in 0..80 {
        a.pass_by(86_400, 21_600, 2);
        b.pass_by(86_400, 21_600, 2);
        a.hear(&mut b);
        a.hear_aside(&mut b);
        b.hear_aside(&mut a);
        assert_eq!(said(&mut b), Some(ModeValue::Paused), "day {day}");
    }
}

/// It leaves the DAO, so it waits like all that does, and says so.
#[test]
fn a_pause_is_said_when_its_vote_is_released() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = with_files();
    a.aside.clear();
    let rev = a.seat().diplomacy_mode().rev + 1;
    let id = a.apply(json!({ "op": "mode", "rev": rev, "value": "paused", "off_rev": 0 }));
    a.pass(300);
    assert!(a.aside.is_empty(), "not final");
    let waits = a.seat().effects_waiting();
    assert!(waits.iter().any(|w| w.effect == molt_core::GatedEffect::DiplomacySend && w.id == id.to_string()), "{waits:?}");
    a.pass(600);
    assert_eq!(a.aside.len(), 1);
    assert!(a.seat().effects_waiting().is_empty());
}

/// One on v0.2.3 says nothing of the switch, so it is not counted on.
#[test]
fn a_pause_is_said_though_an_older_seat_is_first() {
    use molt_core::ext_store::SAYS_PAUSED;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = with_files();
    let peer = super::message_tests::peer(&mut a);
    let near = a.seat().roster();
    let first = super::post::order(&format!("able/{peer}/{}", a.d.now / (3 * 86_400)), &near).remove(0);
    let (now, i) = (a.d.now, a.d.seats.iter().position(|(st, _)| st.member() == first).expect("a seat"));
    a.d.all(|st| {
        if st.member() != first {
            st.cmd_net_mirror_decl(&first, true, 0, now + 9, vec![EXT_FILES_CAP.to_string()], 0, "0.2.3").expect("heard");
        }
    });
    a.aside.clear();
    a.mode("paused");
    for _ in 0..6 {
        a.d.now += 10;
        a.d.beat();
        for (j, (st, _)) in a.d.seats.iter_mut().enumerate() {
            let sent = std::mem::take(&mut st.dip.post.beside.out);
            a.aside.extend(sent.into_iter().filter(|_| i != j));
        }
    }
    assert_eq!(words(&a.aside), [[SAYS_PAUSED, EXT_FILES_CAP]]);
}
